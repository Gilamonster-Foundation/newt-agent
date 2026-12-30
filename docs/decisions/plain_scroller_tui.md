# Decision: newt's chat surface is a plain scroller (amphibious by design)

**Status:** Accepted (decided by Shawn Hartsock, 2026-06-12); **amended
2026-06-17** by #416 — a two-mode deviation adds an opt-in rich inline input
surface on a TTY (see the carve-out below); **refined 2026-06-20** by #527 — the
chat surface now wears two presentation morphologies (LeanTUI / RichTUI), see
`docs/decisions/lean_rich_tui_morphologies.md`; **partially superseded
2026-07-16** by `docs/decisions/live_spill_viewport.md` for one TTY-only,
turn-scoped active-tool output block. The plain-scroller rule still governs the
piped/headless path and all committed output; **amended 2026-08-11** by the
newt-web docking work — the plain-scroller constraints are **scoped to the LEAN
(default) surface + the headless/wyvern path**, and the feature-gated `rich-tui`
surface may now host panes / a live dock-and-session overview (see the amendment
right after the TL;DR); **migration notice added 2026-08-17**: the LeanTUI
*input surface* is scheduled to move to **wyvern-agent**, after which newt-agent
is RichTUI-only for interactive use (see "Migration notice" below).
**Date:** 2026-06-12 (amended 2026-06-17, refined 2026-06-20, partially
superseded 2026-07-16, amended 2026-08-11, migration notice 2026-08-17)
**Related:** newt-agent#89 ("is a rich interactive TUI in-scope for newt's
'sharp minimal binary' identity?" — closed by the newt / gilamonster-agent
split; this doc records the standing answer), PR #301 (the preamble always
shows), #416 (two-mode rich inline input — the amendment), PR #419 (the
`InputSurface` seam that makes it severable), `docs/decisions/mesh_integration.md`
(newt as a mesh worker), `docs/decisions/live_spill_viewport.md` (the narrow
active-tool live-output exception), `docs/decisions/harness_config_panel.md`
(**Accepted 2026-07-28** — a severable, TTY-only footer-launched config panel for
operator dials).

---

## Current scope in v0.9.0

[The scrollback decision](framed_terminal.md#scrollback-decision-for-v090)
keeps native history in Docked, the default interactive presentation. It
limits the alternate-screen exception to an explicit choice of experimental
Framed mode. The original decision below still governs plain output.

## TL;DR

newt is deliberately a **simple line-scrolling terminal application** — like
bash. The chat surface is rustyline input plus `println!` output; the
terminal's own scrollback buffer is the history. There is no alternate
screen in the chat path, no custom scroll region, no panes, no status bars,
no widgets, no mouse handling. The one active-tool exception is the bounded,
TTY-only live spill viewport; it is erased before canonical output is committed
to terminal scrollback.

This is not a temporary limitation. It is a load-bearing design choice:
**newt is amphibious** — the same agent serves a human at a terminal *and*
runs headless where wyvern-agent flies. Advanced TUI bells and whistles
belong in the **gilamonster-agent** and **monitor-agent** repos, not here.

## Migration notice (2026-08-17): LeanTUI is moving to wyvern-agent

**Status: intent recorded, no code moved. Blocked on a ratified prerequisite.**
Decided by Shawn Hartsock, 2026-08-17.

This migration depends on `docs/decisions/agent_line_architecture.md`
(added by PR #1753; not present on this branch) being merged to `main`, and on one unresolved conflict with wyvern's charter, which says
"Headless. No TUI, ever." wyvern's ADR-0002 is stronger and names the exact
dependency this migration would add: "No TUI dependency anywhere in the
workspace (no ratatui/crossterm)." Either that clause is amended or this migration is
retargeted. Until then this section records intent, not an established plan,
and no code moves.

The LeanTUI **input surface** (`newt-tui/src/lean_input.rs`, `LeanSurface:
InputSurface`) is scheduled to be vendored out to **wyvern-agent**. After that
move, newt-agent's *interactive* surface is **RichTUI only**, and lean/rich
feature parity is explicitly **not** a requirement in the meantime. The two
paths may diverge, and rich-only panel work (backend editor, `/summarizer`
panel, rename, adopt-warm) does not need a lean twin.

**What this notice does NOT do.** It does not remove or deprecate the
plain-scroller *output* contract. Rule 2 and the committed-output rules keep
governing **all committed output and the piped/headless path**, because that
contract is what makes newt runnable off a TTY at all. `newt solve` when piped,
`newt-acp-worker`, the eval harness, and newt-as-a-wyvern-worker all depend on
it. "RichTUI only" scopes to the interactive input surface, not to how output is
committed to scrollback.

**Why the code has not moved yet.** wyvern-agent has no landing site today: as of
2026-08-17 it is five crates and ~1.7k lines with no `crossterm` / `ratatui` /
`rustyline` dependency, no `stdin` read loop, and no `newt-*` dependency. Its own
charter test (`crates/wyvern-wire/tests/no_vendor.rs`) frames workers as
"newt-agent instances selected by the `agent-bridle` `Caveats` they satisfy",
so wyvern orchestrates newt rather than hosting a chat surface. The move waits
until wyvern grows a terminal surface to receive it.

**When the move happens**, this document and
`lean_rich_tui_morphologies.md` are both superseded in part, and the amphibious
claim in `CLAUDE.md` needs restating: newt stays amphibious *as a headless
worker*, but no longer ships the lean interactive box.

## Amendment (2026-08-11): the plain-scroller rule is scoped to the LEAN surface

The morphology split (#527, `lean_rich_tui_morphologies.md`) already gives newt two
presentation surfaces behind one `InputSurface` seam (PR #419): the **LeanTUI** (the
default, and the shape the piped/headless/wyvern path always sees) and the
feature-gated **RichTUI** (opt-in, runtime-TTY-gated, compile-time severable). This
amendment draws the plain-scroller line **between those two surfaces** rather than
across the whole chat path:

- **The LEAN surface stays a strict plain scroller.** Everything above — no alternate
  screen, no panes, no status bars, no widgets, no mouse, no live-updating dashboards —
  governs the LeanTUI surface **and all committed output and the piped/headless path**,
  unchanged. This is the surface that must stay amphibious, so it stays plain.
- **The RichTUI surface is no longer limited to the input widget.** It **may** host
  advanced surfaces — panes, a **live dock-and-session overview** (the terminal peer of
  the newt-web docking cockpit), status regions, and live-updating views — because it is
  already **compile-time severable** (wyvern strips it entirely) and **runtime-TTY-gated**
  (a pipe / `TERM=dumb` / a headless flight never receives its cursor controls). The
  "strippability is a requirement" rule (4) and the amphibious rationale are therefore
  **preserved, not bent**: the only path that gains richness is the one that was already
  opt-in and severable.

- **Explicitly-invoked modal surfaces are permitted on RichTUI — including the
  alternate screen** (clarified 2026-08-14, #1677). Rule 2 lists "alternate screen"
  among the things the LEAN path never gets; the #416 carve-out below is careful to be
  *inline, not alt-screen* because it is **always-on** while you type. A surface the
  operator **asks for by name**, which owns the terminal only until they leave it, is a
  different thing, and it is allowed here. The conditions are what make it honest:
  - **Operator-invoked and modal.** It opens on an explicit command (`/transcript`), not
    ambiently, and never during a turn.
  - **It restores the terminal on every exit path**, panic included — an RAII guard, not
    happy-path control flow. Leaking the alternate screen strands the whole session
    invisible, which is worse than any bug inside the surface.
  - **Compile-gated to `rich-tui`, not merely runtime-checked.** The lean binary must not
    contain the surface at all (`ratatui`/`crossterm` being non-optional dependencies is
    not a licence to compile it in).
  - **It reads durable state; it never redefines it.** The conversation record stays the
    single source of truth, terminal frame state is never authoritative, and closing the
    surface loses nothing but a view. Scrollback keeps the canonical printed lines.
  The LEAN answer to the same command must remain expressible as scrolled lines
  (`/transcript` prints the spine), or the revisit rule applies instead.

**What is unchanged.** The four standing carve-outs below and the revisit trigger still
govern the LEAN surface. Canonical *output* stays GFM-Markdown printed lines on every
surface (a RichTUI pane is a projection of that same source, never a second conversation
format — the presentation contract in `newt_web_htmx.md`). A headless flight still
receives exactly the printed lines, no pane. Anything the LEAN surface cannot express as
scrolled lines still triggers the revisit rule — a new decision doc, not a surface change
landed first.

**Why now.** The newt-web docking work
(`docs/decisions/newt_web_docking.md`) surfaces remote agents' sessions in a web cockpit;
its terminal peer wants a live dock/overview pane so a RichTUI operator can watch and
navigate docked sessions coequally with the web. That pane is exactly the kind of
severable, TTY-gated rich surface this amendment permits on RichTUI while the LEAN path
stays plain.

**Forward direction (recorded 2026-08-11, not yet actioned).** The LEAN surface is, in the
end, the **headless/wyvern surface wearing a thin interactive skin** — a plain scroller is
exactly what a stripped flight needs and exactly what a pipe receives. Its natural home is
therefore the **wyvern-agent** repo, and this code is expected to **migrate there over
time**. As it does, newt's *resident* interactive surface trends toward the RichTUI (which
this amendment frees to go rich), while wyvern owns the stripped plain-scroller path. That
migration is a separate effort; nothing in the docking work depends on it, and until it
happens the LEAN surface stays in this repo under the plain-scroller rule above. This note
records the intended destination so a future extraction has a decision to cite.

## Context — the three tiers

The Foundation agent designs form a spectrum, and newt sits deliberately in
the middle of it:

| Tier | Agent | Surface | Authority (ocap) |
|------|-------|---------|------------------|
| Flight (headless swarm) | **wyvern-agent** | None. A very stripped-down version of this same agent design, built for "flight": no TUI creature comforts at all, very light, fully headless. Communicates **only via agent-mesh**. | **Locked into the embedded brush.** No escape hatch, no mechanism to ask for privileges — there is no human on the other end to ask. |
| Amphibious (human + headless) | **newt-agent** | Plain scroller with severable TTY-only input and active-tool spill projections; piped/headless runs keep canonical line output. | ocap by default, with a deliberate escape hatch (`--disable-ocap` / `--yolo`, #297) **for usability testing** — a human-in-the-loop affordance only. |
| Swarm control | **drake-agent** | The interface point for wyvern-agent meshes: like newt-agent, but built specifically for controlling agentic swarms of wyvern-agents organized into flights. | Human-side control plane (its own decision doc when built). |
| Human-facing rich UI | **gilamonster-agent**, monitor agents | Advanced TUI: panes, live status, dashboards, the feature matrix. | n/a here. |

newt is built amphibious **on purpose**: it is the hands-on testing ground
for the same agent design that flies in wyvern. A human can sit in the loop,
drive the agent interactively, and observe exactly what a headless flight
would do — because the interactive surface adds almost nothing on top of the
headless behavior. Every TUI creature comfort newt grows is something wyvern
has to strip back out, and something that makes "what the human tested" and
"what the swarm runs" diverge. Keeping the scroller plain keeps the
amphibian honest.

The authority column follows the same amphibious logic as the surface
column. newt may escape ocap *because* it is the usability-testing ground —
the hatch exists for a human at the keyboard, never for unattended runs.
wyvern flies headless in a swarm, speaks only agent-mesh, and therefore has
no hatch and no privilege-request path at all: the embedded brush is the
whole world. The pairing is the point — the agent design gets its hands-on
testing in newt with the hatch available, and flies in wyvern with the
hatch welded shut.

The practical wins compound with the architectural one:

- **Canonical SSH/tmux/pipe parity.** No persistent alt screen or custom scroll
  region means committed chat output remains line-oriented across SSH, tmux,
  and pipes. TTY-only projections are erased before canonical commit. (See the
  chat-section comment in `newt-tui/src/lib.rs`.)
- **Scrollback is the canonical log.** Committed agent output is in the
  terminal's own history — searchable, copy-pasteable, and capturable with
  `script`/asciinema. An active spill frame may redraw only until its canonical
  completed block is committed.
- **Degrades to dumb terminals.** `NO_COLOR`, `TERM=dumb`, and non-TTY
  stdout all drop to plain text (`color_supported`).
- **Small surface, small deps.** The committed scroller has no general layout
  engine; the narrowly bounded TTY surfaces own their resize/redraw tests.

## Decision

1. **The chat path stays a plain scroller.** Line-oriented input
   (rustyline), line-oriented output, terminal-owned scrollback. Like bash.
2. **No advanced TUI on the LEAN chat path.** The following do not get added
   to it: alternate screen, raw-mode UI loops, scroll regions, panes/splits,
   persistent status bars, full-screen widget frameworks (ratatui, cursive,
   …), mouse handling, or live-updating dashboards. Multi-line redraws are
   limited to the standing carve-outs below.
   *(Scope: as written in 2026-03 this rule said "in newt" and governed the
   whole chat path. The 2026-08-11 amendment below moved the line between the
   LEAN and RICH surfaces; the wording here now matches that scope so the two
   sections cannot be read against each other. Nothing about the LEAN surface
   is relaxed — it is exactly as constrained as it was.)*
3. **Feature pressure gets redirected, not absorbed.** Wants for richer UI
   belong in **gilamonster-agent** (the feature-rich agent matrix that
   inherits newt's published crates) or the **monitor-agent** repos. If a
   newt change seems to need a richer surface, that is the signal the
   feature belongs in those repos — not that newt should grow the surface.
4. **Strippability is a requirement.** wyvern-agent is a stripped-down
   build of this same agent design. Anything added to newt's interactive
   surface must be cleanly severable so the headless core stays light.

### Standing carve-outs (the full list — additions need a new decision)

- **The startup splash** — the first of two ephemeral alternate-screen
  surfaces (see also the `/plan` editor below). It lives in the alt screen,
  vanishes before chat starts, and the inline preamble is printed into real
  scrollback in both `--splash` and `--no-splash` modes (PR #301 — the
  preamble always shows). ratatui is permitted as a dependency *only* for the
  alt-screen surfaces; if both ever drop it, drop the dependency.
  *Splash-first amendment:* the splash now runs **before** the first-run
  wizard (whose cooked-mode menus print into real scrollback after the guard
  drops) and always draws a spinner + status line inside its existing
  alt-screen surface — an extension of this same carve-out, not a new one.
  Background initialization (model provisioning, backend pre-warm) starts at
  splash entry so the beat covers real work.
- **The `/plan` editor** — the second ephemeral alternate-screen surface,
  opened **only on explicit human request** (`/plan edit`) to edit a
  structured plan document as a form instead of hand-writing TOML. Like the
  splash: feature-gated out of the headless/wyvern build, RAII-torn-down so it
  cannot leak (see #302), and on close it prints the canonical plan into real
  scrollback exactly as a headless run would. The plain-text plan document
  stays the source of truth; the chat path stays a plain scroller. Full
  rationale and the cross-tier (wyvern ingestion) boundary:
  `docs/decisions/plan_editor_ephemeral_tui.md`.
- **rustyline's internal raw mode** during a `readline` call (line editing,
  history navigation). Output remains scrolled text.
- **The status in the prompt line** — the status (`<ts> · <model> · <ws> ·
  <mode>`) is folded into the rustyline **prompt** itself, not a separate
  surface:

  ```text
  [2026-06-16 11:59:02] gpt-4.1 | emacs | newt-agent ❯ <input>
  ▸ <output>…
  ```

  This is the cargo-progress-bar trick done for free: **rustyline already
  floats and redraws its prompt line at the bottom** (cursor, resize, redraw),
  so the status sits at the at-rest tail while idle, scrolls away naturally as
  output comes, and stays in scrollback as a greppable per-turn **log marker** —
  **no region, no pinning, no cursor games, no width dependency**. Multi-line
  entry (newt conventions, not canonical editor bindings): **Ctrl-O** inserts a
  newline (reliable, both modes); **Shift-Enter** does too where the terminal
  emits a distinct sequence (many send a bare CR, so it often no-ops); a
  **`"""`/`'''` fence** alone on the first line opens a markdown-style block
  (Enter adds lines, a matching closing fence submits — terminal-independent);
  and a trailing **`\`** continues **bang lines only** (multi-line `! …` shell
  commands — a chat line ending in `\` is literal and submits). Enter submits.
  rustyline's vi mode does **not** implement vi's canonical `o`/`O` open-line,
  and a `bind_sequence` cmd cannot enter vi insert mode — so Ctrl-O is a newt
  convention, not vi (tracked upstream: kkawakam/rustyline#946).

  **Fully customizable** — it is just the default `[tui] prompt` template.
  Tokens come in a readable `$NAME` form and a terse `\x` form: `$TIMESTAMP`/`\t`,
  `$DATE`, `$TIME`, `$MODEL`/`\m`, `$MODE`/`\M`, `$USER`/`\u`, `$HOST`/`\h`,
  `$WS`/`\w`, `$PATH`/`\W`, `$VERSION`/`\v`. An explicit `[tui] prompt` (or
  `NEWT_PROMPT`) wins; e.g. `$USER@$HOST:$PATH # ` (or `\u@\h:\W # `) gives a
  bash-like prompt. `/prompt` lists the tokens live; `newt config` emits a
  documented starter with the default prompt + token comments. `[tui] footer =
  auto` (default) uses the rich default on a TTY and a plain `\w $ ` off one;
  `on` forces rich; `off`/`--plain` forces plain. **Never** rich off a TTY
  (pipes, `newt worker`); `wyvern-agent` strips it.

  > **Rejected: a pinned idle status bar.** A version that pinned the status to
  > the bottom rows via a DECSTBM **scroll region** was prototyped and **backed
  > out** — it fought the terminal's natural scroll (content popped *up* into
  > the region) and the region/cursor teardown corrupted output across turns.
  > The "no scroll regions / no persistent status bars" rule above **stands**.
  > Anything fancier than rustyline belongs in `gilamonster-agent`.
- **ANSI color and column escapes in scrolled output** (header, prompts,
  diff coloring), always behind `color_supported` degradation.
- **Single-line, same-line indicators** — e.g. the `▸ thinking…` indicator
  erased with `\r` (`print_thinking` / `erase_line`). One line, erased in
  place, never a region.
- **The `!` bang-escape** — a prompt line starting with `!` runs the remainder
  as a host command (`bang_command` / `run_bang_escape`) with **inherited
  stdio**, *between* readlines, so an interactive child (e.g. `! pa login`'s
  browser SAML) owns the real TTY and its output scrolls live. No alternate
  screen, no region — it extends rustyline's standing readline carve-out
  (control is out of `readline` when the child runs; cooked mode already
  restored). It is a **human action only**: the model has no channel to type at
  the prompt, so it can never invoke `!`, and it deliberately runs with the
  user's own host authority (no OCAP/Caveats leash — that governs only
  *model*-initiated `run_command`). `wyvern-agent` (no interactive loop) has no
  bang-escape. A `!` line is **recolored live** via rustyline's `Highlighter`
  (bold `accent` `!` sigil + the whole command in the `shell_mode` tint) so it
  reads as obviously *not* a chat message — within rustyline's existing carve-out,
  no region. Two independent slots from a small `[tui.colors]` palette (`accent` /
  `shell_mode` / `dim`, each a named color or `#rrggbb`, or `"none"` to disable
  that slot), defaulting to built-ins and dropped entirely under `NO_COLOR` /
  non-TTY. Multi-line entry uses the trailing-`\` continuation, and the bang line
  is handed to `$SHELL -c` with the `\` intact so the shell does its own
  line-joining.
- **The rich inline input surface** (issue #416 — a deliberate **two-mode
  amendment** to rule 2's "no ratatui in the chat path"). On a TTY, *and* only
  when the `rich-tui` cargo feature is compiled in, newt's input moves from
  rustyline to a ratatui **`Viewport::Inline`** editor (tui-textarea) with a
  status row (live clock + vi/emacs mode) and real multi-line editing incl.
  vi `o`/`O` — the things rustyline structurally cannot do (kkawakam/rustyline#946,
  ruled out of scope upstream). Why this stays honest with the amphibian rule:
  - **Inline, not alt-screen.** `Viewport::Inline` pins a bottom region with no
    alternate screen; submitted turns and model output go to **real scrollback**
    (`insert_before`), preserving the SSH/tmux/pipe/`script` parity above.
  - **Severable + `is_terminal`-gated.** The `newt-tui` crate feature remains
    opt-in, while the default `newt` binary enables it. Even when compiled it
    activates only on a TTY with the rich footer. `--no-default-features`,
    piped/`newt worker`/headless, and **wyvern-agent** keep the lean surface —
    rustyline is also retained for the `\r`-erased spinners.
  - **Severable by construction.** Both surfaces implement the `InputSurface`
    trait (PR #419); the rich one is a feature-gated module so wyvern strips it
    at compile time. This is the "strippability is a requirement" rule (4)
    satisfied, not bent.
  The plain-scroller decision still governs **output** and the non-TTY path;
  this carve-out is scoped to the *interactive TTY input widget* only.
- **The active-tool live spill viewport** — a TTY-only, turn-scoped bounded
  frame beneath one tool's committed audit line. It may redraw retained shell
  output, scroll with Up/Down, and toggle `⧉` expand / `▣` collapse with Space
  or Enter. It is erased before one canonical completed spill is committed;
  pipes, `TERM=dumb`, and builds without `live-spill` never receive its cursor
  controls. Full rationale: `docs/decisions/live_spill_viewport.md`.

## Consequences

- PR review guidance: a diff that introduces `EnterAlternateScreen`,
  ratatui, or raw-mode event loops anywhere outside the splash, the `/plan`
  editor, the feature-gated `rich-tui` input surface, or the active-tool live
  spill viewport (the four standing UI-surface carve-outs) is rejected or
  redirected to gilamonster-agent / monitor repos, citing this decision. The
  rich surfaces must stay runtime-TTY-gated and compile-time severable.
- No persistent or multi-tool live progress panes in newt. The active-tool
  spill is bounded and ephemeral; canonical completion remains printed lines,
  which is also what a headless flight receives in its logs.
- The `run_pilot` stub in `newt-tui` stays a stub here: a full-screen
  pilot/monitor surface is precisely the kind of thing this decision sends
  to the monitor-agent repos.
- Revisit trigger: if newt genuinely cannot express a needed interaction as
  scrolled lines, write a new decision doc that supersedes this one — do
  not land the surface change first.

## Amendment: operator-invoked inspection during a turn (#2444)

The rich cockpit may open its existing alternate-screen output pager on an
explicit F4 press during a turn. This is a read-only operator action: it neither
submits a prompt nor answers an authorization request. The presenter remains
the sole terminal owner and restores the mounted draft on dismissal. Native
scrollback stays native; its old rows are not screen-coordinate click targets.
Pending interaction inspection remains inside the existing inline modal.

## Amendment: windows the operator opens draw on the alternate screen (#3056)

The rich cockpit draws a blocking window at the bottom of the alternate screen
when the operator opened it with a command: a panel such as `/settings` or
`/mcp`, or a form such as `/settings workspaces`. Reserving those rows inline
over a full screen scrolled transcript rows into scrollback, where a terminal
cannot scroll them back, so closing the window stranded the prompt mid-screen.
Leaving the alternate screen restores the primary screen exactly. The presenter
decides, in one place: a window opened while the session is serving a command
the operator typed (a line starting `/`, until the session asks for input
again), and while no turn or operation that command runs is in progress, is the
operator's. The 2026-08-11 conditions hold: such a window is operator-invoked
and never opens during a turn, it is compile-gated to `rich-tui`, and an RAII
guard leaves the alternate screen on every exit path. Anything else (a
permission prompt during a turn or an operation, a clarification, a prompt at
startup) stays an inline modal, so the transcript it asks about stays in view.
A Framed session opens either kind
[inside its frame](framed_terminal.md#blocking-windows) where it can.

## Amendment: a spill excerpt still on the screen unfolds in place

The #2444 amendment sent every inspection of a completed spill to the
alternate-screen pager, because a committed row was nobody's to repaint. Under
the rich cockpit that is only half true. The presenter is the sole writer and
keeps the rows it laid above its block, so it knows what each transcript row
on the visible screen holds. Those rows it can repaint. Rows the terminal has
moved into scrollback it cannot, and this amendment does not touch them.

So the cockpit may replace a committed spill excerpt that is wholly on the
screen with a bounded, scrolling window over the retained body, and put the
excerpt back. Three rules keep scrollback the canonical log:

- **A window only grows while its first row stays on the screen.** Growing
  scrolls the rows above it into scrollback, in order, exactly as new output
  would. Folding moves the block up and leaves blank rows below it; no row is
  ever repainted over one the terminal has already taken, so no row appears
  twice (the #3144 failure).
- **A window is folded before anything pushes it off the top**: new transcript
  rows, a taller block, an inline modal, a resize, or the session ending.
  Scrollback therefore only ever receives the committed excerpt and its named
  recovery command, never a window that looks live (#1263).
- **Old scrollback rows are still not click targets.** An excerpt that has
  scrolled away, or has no room to open, is reopened with `/spill open <id>`
  in the alternate-screen pager, as before.

F4 unfolds and focuses the newest excerpt on the screen. While a window has
the focus, the arrow and paging keys scroll it, Tab and Shift+Tab move to
another excerpt on the screen, Space, Enter or a second F4 folds it, and Esc
returns the keys to the prompt. Any other key returns them and is
then handled as usual, so typing is never swallowed. This is a read-only
operator action: it submits nothing and answers no authorization request.

With `[tui] mouse_viewport` on, the cockpit also reports the mouse at the
prompt: a left press folds or unfolds the excerpt under it and the wheel
scrolls an open window. The cockpit then reports the mouse for the whole
session, idle prompt included, and a terminal that reports the mouse no longer
selects text or scrolls its own history with it. It went on by default on
2026-12-02 because the click went undiscovered while it had to be turned on.
That cost the operator text selection in a multiplexer pane, so it went back
off the next day, until the cockpit selected text itself (below). With that in
place it is on by default again (operator decision, 2026-12-03, after a live
run). `mouse_viewport = false` or `NEWT_MOUSE=0` gives the mouse back to the
terminal.

While it is on, the cockpit gives back what the terminal lost (#3474): a drag
over the transcript rows still on the screen selects text, and the release
copies it, and the excerpt under the pointer is highlighted before a click.
Highlights are painted over rows the presenter owns and are put back before
anything scrolls them, so the terminal's scrollback stays canonical. Rows that
have already left the screen belong to the terminal and cannot be selected
in-app; a terminal's own modifier (usually Shift) still reaches them.

Holding the mouse also takes the wheel from the terminal, and the cockpit cannot
scroll the terminal's history for it: no escape sequence moves a terminal's
viewport. A live run (2026-12-03) showed the cost: the operator could only reach
history by dragging the multiplexer's scrollbar thumb. The original fix
handed the mouse back to the terminal on wheel-up outside an open spill.
That also disabled hover, clicks and selection on earlier prompts. Rich
sessions now use a [bounded reader](pinned_session_history.md) for wheel-up.
Alt+wheel up explicitly hands the mouse back to the terminal. Right restores
clicks, and other keys and pastes restore them while keeping their usual action.

That workaround is the latest in a line of costs that all come from drawing
over rows the terminal owns: wheel and selection stop at the screen's edge,
windows must fold before they scroll away, highlights must be put back before
anything scrolls, and a resize reflows rows the cockpit can only estimate
(#3014, #3041, #3056, #3144). The [v0.9.0 scrollback decision](framed_terminal.md#scrollback-decision-for-v090)
resolves #3509. Docked keeps the terminal's scrollback by default. Only the
experimental, opt-in Framed mode draws its own transcript on the alternate
screen.

It also retires the alternate-screen list of spills that the #2444 amendment
put behind F4 (maintainer decision, 2026-12-01): with excerpts unfolding in
place, the list was a second way to do the same thing. F4 with nothing to
unfold prints one line naming `/spill open`, and opens nothing. The pager
itself stays, behind `/spill open <id>`, and so does F4 inside a pending
interaction, which shows that request's text.

This narrows two earlier non-goals rather than removing them:
`live_spill_viewport.md` ("no attempt to rewrite output that has already been
committed to terminal scrollback") still holds for scrollback, and its "no
promise that an ended tool remains interactively scrollable" now reads "only
while its excerpt is on the screen".

## Rich startup and inspection (#3793)

On Unix the Rich TUI reserves its input area before the session thread
starts. A disabled cue stays visible through setup. Ordinary text, paste
and Enter during this period are discarded. Setup questions still own their
input and Ctrl-C can interrupt startup. A completed setup explicitly enables
the editor. If setup stops early, the presenter shows failure or cancellation
and the retained diagnostics.

**F6** moves between the editor and session history. Use **Right** to open
the startup summary, the arrow or page keys to read, **Left** to fold, and
**Esc** to leave history. Inspecting earlier lines keeps them open through
readiness and resize. The presenter retains up to 512 display lines of
startup output in memory, strips terminal controls, and identifies an
evicted prefix. Reopening the preamble reads that memory. It never repeats
setup, appends to a saved conversation or rewrites native scrollback.

The Rich pager uses a temporary screen for focused inspection.
Some terminals save live rows to native scrollback before reporting
a resize. The temporary screen keeps those rows, including the unsubmitted
draft, out of that history. As with F4 inspection during a turn (#2444),
the presenter keeps the keyboard and the live session. It restores the
primary screen for committed output, questions and exit.

The [Framed terminal decision](framed_terminal.md) supersedes the history
ownership rules here for the experimental, opt-in Framed viewport.

The default Docked session lets the logo scroll. Opting into Framed mode
keeps the header at the top when space permits. It shows the logo and build
version beside live session status, model and plan progress. The operator
can select a header with eight lines, three lines or a single line. Small
panes shrink the header temporarily. The presenter moves the pinned rows
aside while writing to native scrollback.
With a scrolling header the presenter writes the ready artwork and version
once, directly above **▶ Initialization · Session ready**. Both scroll with
the conversation. The logo marks the launch in native history. Click the
summary or press **F6**, **Home**, **Right** to inspect startup messages.
Closing the reader returns to the same draft.
The presenter discards the padding it added for the footer before scrolling.

In a [custom session layout](../../newt-tui/assets/session.yaml), set
`pin: on_reach` on the banner to keep it visible or `pin: scroll` to
let it scroll away. When using the built-in layout, configure it here.

```toml
[tui]
scroll_banner = true       # default Docked mode, false requests experimental Framed mode
header_size = "full"       # full, compact or one-line
spill_window_percent = 40  # includes the handle, clamped to 1 through 100
```

The presenter commits one summary when later output needs the space. The
same terminal writer owns the live rows throughout. Plain sessions, pipes
and headless builds keep the ordinary line-oriented startup.

Before mounting the editor, require terminal input and output, cursor
support and a known size of at least 12 columns by 5 rows. Otherwise use
Stream. A running presenter keeps its lease across resizes. Below 20
columns or 8 available rows, it temporarily removes the pinned header
through the same layout reconciliation that handles a file reload.
Growing the pane restores the chosen layout. A valid reload while small
replaces the old choice. No multiplexer-specific rule is needed.

## Browsing actions (#3792)

With the default Rich TUI and live spill features, each started call has
its own position in **F6** history. Opening a row reads the retained
display. It cannot run the tool. **Tab** and **Shift+Tab** move between
entries. **Enter**, **Space** or a header click toggles detail. **Right**
and **Left** open and close it. Use arrows or paging to scroll. **Home**
selects startup, **End** follows the latest activity and **Esc** returns
to the same draft. Approval questions keep priority over inspection.

A running action shows a bounded tail. Completion folds it unless you
chose to keep reading. A manual fold also lasts through updates. Identical
commands and concurrent calls keep separate reading positions, even
when they share the same saved display. The presenter releases completed
summaries to ordinary scrollback once, in start order. **F4** and
`/spill open` remain available for their existing spill workflows.

The in-memory view keeps at most 512 entries. Details share the session
archive of 64 bodies, 1 MiB each and 8 MiB total. Look for `[truncated]`,
`[expired]` or `[not retained]` when content is unavailable. Thinking
shows elapsed time only. Browsing adds nothing to a saved conversation.

## Prompts, drafts and plans (#3794)

In the Unix Rich TUI the bottom editor keeps its own text, selection and
cursor through status updates, resize and inspection. Enter clears the
draft only after the session, queue or selected member accepts it. A failed
handoff leaves it editable. **End** in the editor remains an editing key.

With the default live spill feature, **F6** also visits conversation
landmarks. A submitted prompt keeps the editor background and starts
with one dim **❯** (**>** in ASCII mode). **\*** marks Newt's reply.
Drag across a prompt with Newt's mouse capture on to copy its displayed
text. Soft wraps disappear on copy. Entered line breaks and spaces remain,
and the chevron and layout padding stay out of the selection.

The default preview of a long prompt shows two lines and a separate
**▸ more...** row. Click to read the rest. Use **▾ less...** below the
text to fold it. The presenter binds a
disclosure to the retained occurrence when it writes the preview. Matching
words in a reply cannot create a control. In history, **Right** opens the
retained text, **Left** restores its preview and the page keys scroll.
Short messages keep their line breaks and spacing. Change the limit under `[tui]` with
`prompt_preview_rows = 5`, or use `0` to show all rows.

While a plan awaits approval, its steps appear inside **Decision required**.
Use **PgUp/PgDn** or the wheel there to read the steps. The response buttons
stay in place. In a Framed session, scroll over the transcript above the
decision or use **Shift+PgUp/PgDn** to read the longer explanation.
**F6** folds the decision to give more space to the transcript.
Only approval releases those steps to the progress panel above the draft.
**No** and **Discuss** keep the proposal available for revision. **Abandon**
clears the steps and their saved progress. The explanation stays in history.

**F7** visits the active plan. Its fold and scroll position are independent
of history. When the last step finishes, the panel and progress count clear
even if you kept the plan open. The transcript gets one collapsed
**Completed plan** entry. Use **F6** to select it, **Right** to read the
checked steps and **Left** to fold them. Without a history archive the
transcript shows the checklist inline. A restored completed plan takes the
same path. Completion, replacement or removal returns focus from the plan to
the enclosing view. **Esc** backs out one level. A permission question has
priority in every view.

History reuses the bounded, sanitized spill archive. Authored text stays
out of `/spill` suggestions. Opening an entry cannot submit it or persist
an additional turn. The ordinary reply renderer still writes Newt's answer
once. Plain and piped chat keep the full line-oriented transcript.

## Editing prompts and answers

Choose `/settings edit-mode vi`, `/settings edit-mode emacs` or
`/settings edit-mode nano` during a session. For one run, set
`NEWT_EDIT_MODE` before launch. To keep a preference, set `edit_mode`
under `[tui]` in your configuration.

In the Rich TUI, each prompt, typed clarification and ordinary visible
text field gets its own NewtUI editor. Editing an answer leaves the
draft and its undo history alone. With mouse reporting on, click the
draft to put the caret at a visible character or return from the plan
or history. A drag over the transcript still selects text.

Vi starts in Insert. Type a few words, press **Esc**, then use **0** to
go to the beginning and **cw** to replace a word. **v** starts a visual
selection. In a field, **Esc** cancels the active editing step first.
Press **Esc** in Normal, or with an empty answer, to go back. Emacs and
Nano stay modeless. **Enter** accepts the answer. In the multiline
prompt, **Ctrl+O** inserts a line break in either modeless preset.

The dialog keeps its own controls. For example, **Space** toggles a
clarification option until you start typing. A paste into a single-line
answer cannot press Enter. Secrets, approval decisions and command
reviews keep their existing input handlers. The plain and piped readers
are unchanged.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:30 EST | Date: 2026-12-27
