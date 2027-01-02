# Radical slash cut: one cockpit, sixteen verbs, one table

> **Update (#3584, #3833).** The old member form and slash command
> were removed. The proposed move into Settings below is historical.
> See [current member controls](../guide/flock.md#work-with-members-in-chat).

**Status:** Proposed — awaiting operator approval or amendment
**Supersedes:** the scope clause of `docs/decisions/harness_config_panel.md`; Q1, Q2 and Q3 of `docs/decisions/slash_command_target_set.md` (superseded text quoted in place, #1999 pattern)
**Depends on:** #1994 (registry + form + receipts), #1999 (/rounds through the recorder), #1986/#1990 (RegionLease), #2003/#2004 (help-drift guard + PTY acceptance). Main at `bff1967c`.

---

## 0. The amended deciding line

The operator's line from #1981 stands as written and is quoted here permanently:

> "a verb that merely sets a value is absorbed; a verb that performs stays"

Tonight's directive amends it from the same authority:

> "I want to radically simplify the '/' commands by leaning heavily on a very very rich '/settings' TUI" · "I want to eliminate most of the other '/' surfaces with a few specific exceptions."

**The amended rule.** A verb survives only if **all four** hold:

1. it **performs** — it does not merely set a value;
2. it is wanted **mid-turn or mid-task**, where a modal shell is barred from opening (`plain_scroller_tui.md` condition 1);
3. its answer must be **one typed line on a pipe** — a headless dependent (`newt solve` piped, `newt-acp-worker`, the eval harness, newt-as-a-wyvern-worker) uses it;
4. it is **charter-barred from or nonsensical inside** `/settings` (renders conversation/tool/agent content, or is the escape hatch used when the shell is wedged).

Everything else is a section, a field, or a deep link. Sixteen verbs pass. Sixty-five commands become sixteen.

---

## 1. The exception list — sixteen verbs

| verb | one-line justification |
|---|---|
| `/settings` | the cockpit itself — every value journey ends here |
| `/help` | the discovery bootstrap; a section of /settings cannot teach you /settings exists (absorbs `/docs` as a topic) |
| `/exit` (`/quit`) | leaving is one keystroke and must work when every richer surface is wedged |
| `/status` | the mid-task glance — read-only scrollback, absorbs 8 read verbs as topics, zero receipts by construction, and the shape a piped script consumes |
| `/new` (+ lifecycle family) | session boundaries are acts, not values; **semantics read precedes registration** (see §5 PR2) |
| `/resume` | the front door back into work: a chooser over a runtime inventory with a free-text query, absorbs `/recall` + `/conversation` |
| `/transcript` | viewer over conversation content — charter-barred from /settings |
| `/compress` (`/compact`) | the context-wedged rescue, wanted exactly mid-turn when the modal is barred |
| `/remember` | deterministic verbatim capture without spending an inference turn; free prose tail, works on a pipe |
| `/dock` | security kill-switch — emergencies do not navigate menus, and it must work headless on a wedged box |
| `/roadmap` | plan-loop performer (next/done/drive) rendering work-product; absorbs `/tree` (and `/plan` until #4068) |
| `/nav <verb> <args>` | 13 deterministic zero-inference code queries + `/search` + `/retrieval` under one prefix — **OPERATOR-CALL** (§6 Q1) |
| `/spill` | mid-run inspection of truncated tool output — charter-barred content viewer — **OPERATOR-CALL** (§6 Q4) |
| `/cd` | shell reflex; registered into the registry for the first time |
| `/dgx` | fleet ops with long-running progress on the daily-driver box; the shell has no progress machinery — **OPERATOR-CALL** (§6 Q2) |
| `/tab` | window switching; Alt chords are broken on macOS (the recorded reason slash twins exist, chat.rs:3786) — **OPERATOR-CALL** (§6 Q3) |

Rejecting Q1–Q4 as recommended moves the endgame between **13 and 18** commands. The `!` bang escape is not a slash command and is untouched.

---

## 2. Full disposition table (all 65 + ghosts)

Endgame surfaces: **VERB** (exception) · **Native** (a settings field, no slash token) · **Section** / **SectionAction** (inside the cockpit, reachable by deep link) · **Retired** (permanent pointer row; names its replacement forever, never dispatches).

### Editor
| cmd | endgame | receipt | slice |
|---|---|---|---|
| `/edit-mode` (`/vi` `/emacs` `/nano`) | Native (Field::EditMode, landed) | Journal (landed) | done; shims die PR14 (−1 cmd, −4 tokens, pre-declared) |

### Memory
| cmd | endgame | receipt | slice |
|---|---|---|---|
| `/memory` | Retired → `/status memory` | **truthing:** row is `Missing` with a read-only description — verify; if it writes nothing, reclassify `None_` **with the argument recorded in this doc** | PR1 (truthing), PR3 |
| `/recall` | Retired → `/resume find` | None_ | PR6 |
| `/remember` | **VERB** | parked Missing → event journal (§4.4). Not reclassified. | survives |
| `/search` | Retired → `/nav search` (whole verb; pin/exclude/rejects are per-run retrieval state, not settings) | None_ | PR11 |

### Meta
| cmd | endgame | receipt | slice |
|---|---|---|---|
| `/byline` | Retired → `/status byline` | None_ | PR3 |
| `/config` | Retired → `/status config` (show half); the edit half **is** /settings | None_ | PR3 |
| `/docs` | Retired → `/help docs` | None_ | PR3 |
| `/exit` (`/quit`) | **VERB** | None_ | — |
| `/help` | **VERB** | None_ | — |
| `/info` | Retired → `/status` (default view) | None_ | PR3 |
| `/settings` | **VERB** — the cockpit | Journal (landed) | PR4–PR13 |
| `/setup` | SectionAction `/settings backends add` (wizard re-homed); fresh-box auto-open **dual-gated: TTY ∧ interactive origin**, else one plain line naming the deep link | Journal on the resolved backend; secrets stay in the encrypted store, the receipt records *that* a key was set, never the key | PR9 |
| `/status` | **VERB** — topics: info (default), config, version, workspace, loadout, byline, memory, models | None_ by construction | PR3 |
| `/version` | Retired → `/status version` | None_ | PR3 |
| `/workspace` | Retired → `/status workspace` | None_ | PR3 |

### Model
| cmd | endgame | receipt | slice |
|---|---|---|---|
| `/backends` (`/backend`) | Section `/settings backends` — **Q2 fold #1** (§3.5); LINK-mode fallback if the locals precondition slips | Journal on the resolved choice via `apply_and_record`; Missing −1 | PR9 |
| `/dgx` | **Retired → `newt dgx` shell command** (Q2 reversed, #3571); nothing built under `/backends` | None_ | #3571 |
| `/model` | Native (runtime-seeded Choice built at ask time) | Journal; Missing −1 | PR9 |
| `/models` | Retired → `/status models` **and** visible in the Backends section (headless read vocabulary stays uniform) | None_ | PR3; the typed verb answers with a pointer since #3571 (`/models capabilities` goes with it) |
| `/probe` | SectionAction `/settings backends probe`; `probe reset` is a real state wipe | reads None_; **`probe reset` is a truthing raise in PR1** — an unrecorded mutator registered as Missing, destination = event journal | PR1, PR9 |
| `/summarizer` | Native field(s) | Journal; Missing −1 | PR9 |

### Navigator (13) — all Retired → `/nav <verb>`, **each keeping its own help line**
`/callees` `/callers` `/compare` `/def`(`/goto`) `/export` `/hierarchy` `/impact` `/implementations`(`/impls`) `/map` `/tests` `/text`(`/grep`) `/type` (+ ghost alias `inspect`) `/uses`(`/refs`) — all `None_`, all **PR11**. The N1 verb match becomes `/nav`'s parser (one site, recounted, not removed).

### Session
| cmd | endgame | receipt | slice |
|---|---|---|---|
| `/allow` | SectionAction `/settings permissions allow …` (resolves the fake-alias registration) | grants are events, not value transitions → **parked Missing row retained**, destination = event journal | PR10; landed #3571 as a line door onto the `/permissions` arm (`/allow` was only ever its alias) |
| `/compress` (`/compact`) | **VERB** (action half); trigger/policy knobs → Context fields | run derivation, deliberately out of the settings journal; **parked Missing, not reclassified** | PR7 splits |
| `/context` | Section Context (strategy, features, trigger as fields; stats as view) | Journal per field; Missing −1 | PR7 |
| `/conversation` | Retired → `/resume` (list/show/restore/rename/delete as chooser actions) | parked Missing → event journal | PR6 |
| `/crew` | Section `/settings crew` (existing `crew_form` re-homed) | Journal; Missing −1 | PR12 |
| `/dock` | **VERB** (kill-switch); peers also read-only in Permissions | `disable` parked Missing → event journal, sequenced **before** window close | survives |
| `/mcp` | Section `/settings mcp`; LINK-mode fallback if the `mcp`-to-core precondition slips | durable config writes Journal; Missing −1; session mute is session-scoped state → parked, no scope field is added to `SettingChange` | PR10 |
| `/permissions` | Section `/settings permissions` (posture field + audit + grants + decision reopen) | posture Journal (Missing −1); audit None_; grants/reopen parked SectionAction rows | PR10 |
| `/rename` (`/name`) | **VERB** — Q5 answered *conversation metadata* (see §7 Q5); the free-text carve-out was ported anyway and generalized to `Text` fields | parked Missing → event journal, with the conversation ops | PR5 (answered) |
| `/resume` | **VERB** — absorbs `/recall` + `/conversation` | run-state; parked | PR6 grows it |
| `/roadmap` | **VERB** — absorbs `/tree` (and `/plan` until #4068) | parked Missing → event journal | PR12 |
| `/spill` | **VERB** (OPERATOR-CALL Q4); its `detail` knob leaves for Context | views None_; `reset` parked Missing | PR7 splits knob |
| `/tab` | **VERB** (OPERATOR-CALL Q3) | parked Missing (view state) | survives |
| `/transcript` | **VERB** | None_ | — |
| `/tree` | Retired → `/roadmap tree` | None_ | PR12 |
| `/undo-lock` | SectionAction `/settings permissions decisions reopen` — deep link is line-based so it works mid-flow where the modal cannot | **row retained as parked Missing** (#1749 reversals stay counted until the event journal lands) | PR10; landed #3571: the `/settings permissions decisions reopen` row carries `Receipt::Event` and journals as `/undo-lock` did |

### Tuning
| cmd | endgame | receipt | slice |
|---|---|---|---|
| `/cognition` (`/psyche`) | Native (landed); the `/psyche` **panel** becomes the Session section view (Q1 superseded by argument, §3.6) | Journal (landed) | panel fold PR8 |
| `/detail` | Native (Context) | Journal; Missing −1 | PR7 |
| `/loadout` | Retired → `/status loadout` (+ Audit section resolution view) | **truthing:** row is `Missing` on a read-only description — verify and reclassify `None_` **with the argument recorded**, exactly as `/memory` | PR1, PR3 |
| `/markdown` | Native | Journal; Missing −1 | PR4 |
| `/mode` | Native | Journal; Missing −1 | PR4 |
| `/nudge` | Native (landed) | Journal (landed) | done |
| `/persona` | **VERB** — it PERFORMS (criterion 1): `chat.rs:5500` rotates the conversation id, then resets memory, the system prompt, the artifact store, the preference pin and the backend route. A CRUD panel is its own later slice | parked Missing → event journal | corrected in PR5 |
| `/plan` | **VERB** again since #4068: shows, runs or clears the session's own plan. PR12 had retired it → `/roadmap` | never writes a setting | PR12, #4068 |
| `/posture` | Native (Permissions) | Journal; Missing −1 | PR10 |
| `/prompt` | Native (Text); **quoted-template parsing preserved in the deep link**; rich edit via the panel field editor, never `InteractionView` | Journal; Missing −1 | PR5 |
| `/retrieval` | Retired → `/nav retrieval` — mis-registration fixed (only live handler is the nav ledger); old Absorb row quoted in place | None_ | PR11 |
| `/rounds` (`/tool-rounds` `/max-rounds`) | Native (landed; derivation verbs survive as `/settings rounds double`) | Journal (landed, recorder-pinned) | shims die PR14 |
| `/tenacity` | Native (landed; retired redirect stands) | Journal (landed) | done |
| `/thinking` | Native (landed) | Journal (landed) | done |

**#3571:** `/edit-mode` (`/vi` `/emacs` `/nano`), `/detail`, `/markdown`, `/nudge`, `/posture` and `/prompt` are now pointers at their `/settings` fields. `/rounds` (`/tool-rounds` `/max-rounds`) and `/summarizer` are pointers too, reached through line doors: `/settings rounds <n|double|unlimited|config|reset|show>` rewrites onto the existing `/rounds` arm and `/settings summarizer [args]` onto the existing `/summarizer` arm (`status_topics::settings_door`), so the configured round baseline and the summarizer config still come from where they always did. A bare `/settings rounds` still opens the form. Both rows keep their receipt column. `/models` is visible through `/status models`; a model list inside the Backends section is not built, because that section is a link row to the `/backends` panel (see Out of scope in the PR) and hosts no read of its own.

### Ghost annex (unregistered today — outside every ratchet)
| token | endgame | note |
|---|---|---|
| `/cd` | **VERB**, registered; `strip_prefix` shape rewritten into the counted interception form | PR2 |
| `/new` `/clear` `/end` `/restart` `/start` | registered **after a semantics read** — chat.rs:4487–4504 shows `/start` switches *without* finalizing while `/new` finalizes with note extraction. Only tokens proven identical become aliases; distinct behaviors keep distinct rows or become `/new` arguments | PR2; `/end` → pointer to `/new` and `/start` → `/new --keep [title]` (#3571) |
| nav alias `inspect` | registered alias of `/nav type` | PR11 |
| `!` bang escape | untouched — not a slash command | — |

---

## 3. The cockpit

### 3.1 Sections (index order = journey frequency)

1. **Session** — tenacity, cognition, thinking, nudge, rounds, mode, edit-mode, markdown, persona, prompt template, title
2. **Backends** — active backend, model, summarizer (runtime-inventory menus built at ask time); add (the old `/setup` wizard flow), edit, remove, probe, models matrix
3. **Permissions** — posture field, grants, prompted-decision audit, decision reopen (old `/undo-lock`), dock peers (read-only)
4. **MCP** — server list, session mute, durable enable/disable/auth
5. **Context** — strategy, feature toggles, compaction trigger policy, spill detail, memory/stats view
6. **Crew** — the existing `crew_form` wizard re-homed
7. **Audit** — receipts-journal viewer (`read_jsonl` + `is_intact` per line), loadout resolution, resolved-config dump

**Hard exclusion, carried forward from `harness_config_panel.md` constraint 2:** no section ever renders conversation, tool output, or agent-produced content. That cap is what stops /settings becoming a second conversation surface, and it is why `/transcript`, `/spill`, `/resume` (whose chooser shows conversation search hits) and `/roadmap` are verbs, not sections.

### 3.2 Navigation

Index = section list with current-value summaries (the shipped `field_menu` grown; it already shows values per row). Accelerator keys per section. `/` inside the shell filters rows fuzzily — **over the one registry table**, which is also the source the help corpus and palette derive from, so it is not a second command list (`palette.rs:11-15`).

### 3.3 Per-surface story

**RichTUI** — one parent event loop hosting the existing pure `PanelState`s as section states under **one** `RegionLease`. Open with `Shift` (config_panel precedent). **Resize uses `relocate` with `Refuse` (checked request) or `SuspendHolder` (report of a done move) — never `Shift`, which `relocate` rejects outright** (`arbiter.rs:332`). `InlineGuard`/`RawModeGuard` for raw-mode discipline (never the bare `enable_raw_mode` pair). Compile-gated to `rich-tui`, runtime-TTY-gated, operator-invoked, **never mid-turn**, RAII restore on every exit path including panic, reads durable state and never redefines it.

**Plain scroller / lean** — every section keeps a typed `InteractionDefinition` projection walked with the `crew_form` `Step::next` / `Fold` machine. The lean answer stays scrolled GFM lines, so the revisit rule never fires. Committed output is unchanged on every surface.

**Headless / piped** — three rules, all testable:
- **Reads print; they never open.** `/settings <section>` on a non-TTY prints the section's rows as plain lines. `/status <topic>` is a verb and always prints. A section *browse* never becomes the only route to a datum a script reads today.
- **Never prompts.** Bare `/settings` on a pipe prints the index and exits; EOF/Esc/Ctrl-C are `HumanQuestionOutcome` variants, never an implied answer. The `/setup` fresh-box auto-open is gated on **TTY ∧ interactive origin** and degrades to one line naming `/settings backends add`.
- **Discovery is bounded.** Every section action that performs runtime discovery (backend reachability, MCP connection, probe) takes a deadline; on expiry it prints an honest refusal naming what was unreachable. No spinner, no cursor controls, no hang. This is a named acceptance test, not a note.

**Web** — **parked, not claimed cheap.** `newt-web/src/shell.rs:341-352` extracts exactly one `ControlKind::Choice` and fail-closes to an empty string otherwise, and the permission gate is today's only publisher into the offer store. Multi-section web is a real multi-control renderer plus offer-store wiring, and `apply_and_record` is `pub(crate)` in `newt-tui` — a web write needs either a deliberate visibility change with a new pinned-call guard, or the mutation to move to core. Out of this train; filed separately.

### 3.4 Free text

`InteractionView` renders `ControlKind::Text` as a static row and returns `Cancelled` on Enter with no options (`interaction_view.rs:200-208`). So: **rich** free text uses the panel field editor (`backend_panel` FIELDS) or `rich_input`, never the interaction widget; **plain** uses the existing modal line; **headless** uses deep-link trailing args, with the `help_request` free-text carve-out (lib.rs:12529) ported to `/settings title <text>` and the quoted-template parsing (`commands/settings.rs:40-75`) preserved for `/settings prompt set "<template>"`.

### 3.5 Q2 answered, three reasons and three answers

> *Superseded (target_set.md:59-69):* "A `/settings` field has a closed value set known statically; these enumerate a runtime inventory that has to be discovered… Listing one is work, not a menu." · "`/backends` also performs." · "`/settings` may one day link to them; it does not absorb them."

1. **Runtime inventory.** The `InteractionDefinition` machinery never required static vocabularies — only the `Field` rows did. A section loader performs the discovery `backend_panel`'s `PanelSeed` resolution performs today (`backend_panel.rs:170-183`), then builds the menu. *Same work, new home.* The doc's sharp half — listing is work that can hang or half-fail — is answered by §3.3's bounded-discovery rule: a deadline, a partial-inventory render that marks what was unreachable, and an honest refusal on a pipe.
2. **`/backends` performs.** The #1999 template scales: the chooser performs discovery and the switch through the same owner (`apply_backend_choice`), and the resolved choice lands through `apply_and_record`, finally paying the panel's `Receipt::Missing` debt. **The #1999 precondition is carried, not assumed** — see §5's precondition gate.
3. **Link, don't absorb.** Kept as a **live declared fallback**, not spent: if the parent-loop work in PR8/PR9 slips, or a precondition slice stalls, the section lands in **LINK mode** — the /settings index links to today's panel, which keeps the receipts and the index entry without the single surface. Q2's concession is the retreat, and it is written into the migration.

### 3.6 Q1, cited correctly

> *Superseded (target_set.md:43-57):* the `/psyche` panel and status view "perform, so they stay exactly where they are"; the "second surface to keep in sync for the sake of a name" line was the doc's reason for **rejecting** a rich rendering of /settings, on the ground that the form already renders on three surfaces.

All three designs cited the rejection as licence to build the thing it rejected. The honest answer: **the panel's performance is dial editing**, and the cockpit's Session section reproduces it under one lease through the same setters, with receipts the panel never wrote. We supersede Q1 by argument — one surface, same setters, receipts gained — not by misquoting it. The `/psyche` verb gets a `retired_dial_redirect` naming the Session section, zero-write, wording-pinned.

### 3.7 Q3, answered by the directive plus a mechanism

> *Superseded (target_set.md:71-77):* grouping the 13 navigator verbs "would cut 12 rows off the top-level count while removing no knob and adding no provenance, which is the count moving without the problem moving."

The residue is real and the directive answers only half of it (tonight the count *is* the problem). The other half is answered mechanically: **each `/nav` subverb keeps its own `help_lines()` row**, so the palette still fuzzy-completes `callers`, discovery is not spent to buy the number, and the #2003 ratchet covers every subverb. If the operator rejects the fold, the 13 verbs return and the endgame is ~29 commands (§6 Q1).

---

## 4. Receipts and provenance

### 4.1 One table, one receipt authority

The registry stops being a *slash-command* table and becomes the **register of settings and commands**. Rows gain a surface:

```
Surface::Slash        // dispatchable verb (Keep / Absorb / Panel as today)
Surface::Native       // a settings field with no slash token
Surface::SectionAction// an operation inside a cockpit section
Surface::Retired{replacement}  // permanent pointer data; never dispatches
```

This single change resolves three findings at once:

- **Row-death no longer disarms receipts.** `receipt_for()` stays exactly what it is: one fail-closed lookup on one table (`slash_registry.rs:583-585`). An absorbed verb's row does not die at window close — it becomes `Native` and keeps its `Receipt::Journal` declaration. No second table, no disjunction, no forgeable destination.
- **Section actions cannot launder.** They are rows. `the_receiptless_state_mutators_are_counted_and_only_shrink` counts `Receipt::Missing` across **all** rows, whatever their surface, so moving `/undo-lock`'s reopen or `/probe reset` inside a section does not remove it from the debt.
- **`every_settings_field_is_registered_as_absorbed` stays a real join**, widened to accept `Slash+Absorb` **or** `Native`, and made **bidirectional**: every `Field` names exactly one row, and every `Native` row names exactly one `Field`. Likewise every `SectionAction` row must be named by a section's action table. You cannot hide a command as a field or an action.

### 4.2 Ratchets, redefined once and declared

| guard | new form |
|---|---|
| surface only shrinks | `slash_dispatchable_commands() <= 65` and `slash_tokens() <= 79`, counting **only** `Surface::Slash` rows; anti-vacuous: the count must be ≥ the exception-list size |
| total rows | may grow (fields + retired pointers), pinned by the bidirectional joins above, never by a bare `len()` |
| receiptless mutators | `Missing` counted across **all** surfaces; shrink-only **after PR1** |
| interception sites | unchanged, `== 21` exact, edited only on a real recount |
| retired pointers | every `Retired{replacement}` must resolve to a live row or field — no dangling pointers, ever |

**One declared truthing raise, in PR1 only.** PR1 may *raise* the `Missing` count, itemized line by line, to register mutators that exist today and are registered as read-only (`probe reset` is the confirmed case). This is "growth is the plan" in its intended sense: the alternative is laundering. After PR1 the number only falls. Symmetrically, PR1 reclassifies `Missing`→`None_` **only** for rows verified to write nothing (`/memory`, `/loadout` — both `Missing` on read-only descriptions), and **each reclassification carries its argument in this doc**. No row is reclassified by convenience: `/compress`, `/remember`, `/spill reset` stay counted.

### 4.3 The mutation path is unchanged

`apply` stays private; `apply_and_record` is the only route; `via` is the verb the operator actually typed; no-ops are recorded; recording is best-effort and never load-bearing; aliases survive in `accepts()`; values canonicalize so one value is one address.

**New: `via` for in-shell edits.** A cockpit edit records `via = "/settings <section>.<field>"` and applies **on commit** (`:w`, or Enter on the value menu), never per keystroke — a dial swept across five values writes one receipt, not five.

### 4.4 Operations do not go in the settings journal

`SettingChange` is a from→to transition on a named setting, and `apply_and_record` derives `from` from `field.value_now()`. A grant, a note append, a dock kill, a conversation delete, a decision reopen has no prior value. **Therefore this design mints zero new `SettingValue` variants for operations** (against nine in one alternative and five in another). Those rows stay `Missing` and *counted*, with a named destination: an **event journal** — a separate, content-addressed record type filed as its own issue and **sequenced before the window close** (§5 PR-E). If it slips, the parked set stays parked and honest; it never gets a fabricated baseline and never gets reclassified.

Any genuinely new *value* type (none is currently required) widens `SettingValue` wire-disjointly with a named disjointness regression test — `#[serde(untagged)]` means a variant that serializes like a bare string re-addresses every receipt on disk.

The solve-path separation stands: `--max-rounds` on a headless run is recorded by the invocation carrying it, not by the settings journal.

**What building it found (2026-09-05, #2085).** The event journal was specified
here as "a separate, content-addressed record type". Grounding it against the
code turned up that `newt-core` already had **two** journals with **three**
different integrity guarantees between them:

| journal | addressing | catches an edited row | catches a deleted or reordered row |
|---|---|---|---|
| `settings_receipt` | `ContentId` per row | yes | **no** |
| `denial_journal` | **none** | no | no |

`SettingReceipt::is_intact` re-derives the address from the receipt's **own**
bytes, so it catches an edit and cannot catch a removal — every row is
independently valid, and so is any subset of them. Both files independently
describe `ts_claim` as *"append order remains the ordering ground truth"*, and
neither verifies append order.

Two consequences for this design:

- **PR-E is a chained journal, not a third flat one.** `MerkleNode<T>` addresses
  a node over its payload AND its parent, which is what makes a deletion or a
  reorder detectable. Building a third shape beside the two is the sprawl the
  reuse discipline exists to prevent.
- **A chain still cannot see its own truncation** — lopping off the last N lines
  leaves a valid shorter chain. That is why the Authority Register's law is
  *chain-plus-one-ref*: the chain, plus a head reference stored **separately**.
  A head kept inside the journal would be truncated along with it.

**What WIRING it found (2026-09-05, #2085 PR-E2).** The six rows the table
above parks are not the six this section's list names, and reading the code is
what separated them:

- **The permission GRANT is not a slash command.** `/allow` and `/permissions`
  share one arm in `chat.rs` that prints the session's decisions and the audit
  tail and refuses every other argument — its comment says *"Read-only by
  design"*, and the code agrees. Grants are minted in
  `permissions::PromptPermissionGate::record`, which already writes
  `permission-log.jsonl` — a **fourth** flat log, alongside the two above.
  Moving it onto the chain is the migration this section names and does not
  sequence, and `/allow` cannot carry a receipt until PR10 gives it the
  `/settings permissions allow …` mutating path the table promises. So the two
  rows stay `Missing`, honestly, and `EventKind::Grant` is first used by the
  other ungating there is: `/dock enable`.
- **`/rename` and `/resume rename` are two mutators, not two doors.** One
  retitles the conversation you are IN (`store.rename` on
  `active_conversation_id`, creating the row when there is none); the other
  retitles one you NAME (`handle_conversation_command`). Two rows, two events,
  distinct `via`.
- **The receipt column now names two destinations.** `Receipt::Journal` is a
  `settings_receipt` row; `Receipt::Event` is a chained event-journal line.
  One variant covering both would make the generated target-set doc name the
  wrong file for six rows, and would let each writer read the other's rows.

This is a **correction to §4.5's "durable" list**: the `settings_receipt`
*format* is durable, its *integrity guarantee* is not the one to carry forward.
Migration posture per CLAUDE.md is one importer then one encoding, so
`settings_receipt` and `denial_journal` join the chain rather than keep their
own weaker shapes.

### 4.5 The wyvern lens on where to spend

Durable: the field/section schema (`InteractionDefinition`s), the `settings_receipt` format, the config-key and permission-name vocabulary, the registry and its conformance tests. Disposable: the ratatui shell. PR8's rendering work is written knowing the rewrite discards it, and no TUI code moves down into wyvern.

---

## 5. Migration train

Every slice: `UPDATE_DOCS=1 cargo test -p newt-tui the_target_set_doc_is_generated_from_this_registry`; regenerate `newt-eval/tests/golden/help-surface.golden` when `help_lines()` moves; update the scattered containment assertions it breaks (`lib_tests/skills_integration/help_corpus.rs`, `env_resolution.rs`, `core.rs`); extend the PTY grid (`settings_form_pty_test.rs`); `scripts/docs_check.py`; zero clippy; one issue per PR; no push to main; a mutation-proof red list in the PR body naming the test that goes red per stubbed mechanism. The palette never needs an edit — it is corpus-derived.

**The precondition gate (applies to PR7, PR9, PR10).** No section lands until the state its receipts must read lives in core — `a receipt writer cannot read a local` (#1999's stated precondition; the locals are named in chat.rs:3036/3049/3233). Each of those slices **opens with its own relocation step**, or the section lands in **LINK mode** (§3.5 answer 3). This is why `/resume`, `/compress`, `/spill`, `/roadmap`, `/dock` stay verbs: they keep their chain blocks and their locals, and need no relocation at all.

### 5.1 The LINK-mode ledger — what is deferred, and what unblocks it

**Status: LINK mode is being SPENT, and this is the running account of it.**
§3.5 answer 3 kept it as a live fallback; PR9 is the first slice to take it,
and on present evidence PR10 will too. That is not a failure of those slices —
they deliver the index row, the receipts and the vocabulary — but it means the
cockpit's *single surface* is being **deferred, not delivered**, and the
deferral has one cause and one exit.

| section | slice | state | why |
|---|---|---|---|
| Session | PR8 | **hosted** | its panel already owned every value it writes |
| Backends | PR9 | **LINK until #1139** | its commit path is the read-model/write-model split `runtime.rs` names as #1139's remaining step — not a value relocation |
| Permissions (read half) | PR10a/b | **HOSTED** | a read-only section has NO commit path, so the precondition does not apply |
| Permissions (write half) | PR10c | **posture DONE**; grants/reopen parked | `ActivePosture` + `build_posture` moved to `newt_core::posture`, so the field installs through one writer. Grants and decision-reopen stay parked for the event journal (§4.4), which is a record type, not a relocation |
| MCP | PR10a2 | **BLOCKED** | no chooser yet; `mcp` is a live connection handle, not a value that relocates |
| Context | PR7 | n/a — fields, not a section | the two live knobs relocated cleanly (`compaction`, `detail`) |

### Correction (PR10a): a READ-ONLY section does not need LINK mode

**Recorded because this ledger said otherwise a day earlier**, and the
correction is worth more than the original entry.

§5.1's rule reads "a section must LINK while its commit path reads `run_chat`
locals". A **read-only** section has no commit path *at all* — it renders lines
it was handed and reports that nothing was applied — so the precondition it was
waiting on never applies to it. The Permissions chooser is hostable today.

That splits the row in two, and the split is the useful part:

- **The read half** — status and the permission audit — is pure. Both
  `permissions_command_lines` and `permission_audit_lines` already produce the
  exact text `/permissions` prints, so the panel renders *the verb's own
  words*: there is no second rendering to drift.
- **The write half** — the posture FIELD, grants, decision-reopen — is what
  actually needs #1999. `handle_posture_command` preloads a named skill body
  and applies a permission clamp; that is not a value assignment however much
  the table makes it look like one.

**The general lesson for the remaining sections:** ask whether the section
*writes* before assuming it needs the relocation. LINK mode is for a section
whose commit path is out of reach — not for every section whose neighbours'
are. Audit-style views are hostable now.

### MCP: LINK mode still does not apply

**Recorded because the train assumed otherwise.** §5's precondition gate names
PR10 as a slice that "opens with its own relocation step, or the section lands
in LINK mode". Neither is available:

- **There is no panel to link to.** The row is `Disposition::Panel` — the
  register's own word for *"a chooser that needs a usable region first
  (#1979)"*, i.e. the surface is future work. `/mcp` today is a text command
  over a live connection handle, and there is no `mcp_panel`. LINK mode links
  to *today's panel*; for `/mcp` there is not one. (`/permissions` was in the
  same position until PR10a built its chooser — see the correction above.)
- **And the state is not a value.** `mcp` is a live connection built with
  `block_in_place` at `chat.rs:1940`. Unlike `active_posture`, relocating it is
  not "move a value into core behind one writer" — the handle owns a
  connection, so the MCP section needs a seed-and-act split like the backend
  chooser's, not a relocation.

So PR10 is blocked on **#1979 (build the panels) and then #1999 (relocate the
state)** — in that order, and neither is a slice of this train. `/posture` as a
Native field is blocked by the same thing at a smaller scale:
`handle_posture_command` preloads a named skill body and applies a permission
clamp, so it is not a value assignment even though it looks like one in the
table.

**What this means for the endgame count.** The train's ≈16-command target
assumes Permissions and MCP become sections. They cannot until #1979 lands, so
either the target moves or #1979 joins this train's critical path.

> **OPERATOR CALL, 2026-09-05: #1979 joins the train.** The target stands; the
> panels get built inside this line of work rather than the count being
> relaxed to fit what exists. Recorded here because it changes the critical
> path, not just a slice.

**Sequencing that decision.** PR10 is now three steps, and the order is forced
by what each one needs from the last:

| step | content | gate |
|---|---|---|
| **PR10a** | `#1979` — the Permissions chooser and the MCP chooser as `panel::Screen`s, driven by `panel::drive` like every other panel. No command changes, no registry movement. | the panels exist and are unit-testable with `Screen` doubles, the way `shell.rs` is |
| **PR10b** | both become **LINK rows** in the shell index, per §5.1's rule | index shows four rows; ledger rows updated from BLOCKED to LINK |
| **PR10c** | `#1999` for `active_posture` and the grant path → the sections become **hosted**, `/posture` becomes a field | ledger rows retire; `Body::Link` loses members |

PR10a is the one that unblocks anything: until a panel exists there is neither
a section to host nor a surface to link. It is also the one that can be built
without touching `run_chat` at all, which is why it comes first.

**A note on scope honesty.** #1979 was scoped as "a chooser needs a usable
region" — the region work landed with `RegionLease` and the shell. What remains
is the choosers themselves, which is UI construction against state that already
resolves. That is a real slice, not a hidden project; the hidden project is
#1999 behind it (PR10c), and §5.1's ledger is where that stays visible.

**The one cause.** A hosted section must run its commit path from inside the
shell's loop, and those paths read state that lives in `run_chat`. Hosting them
without relocating that state means duplicating the commit block — which is how
two paths come to disagree about what a switch did — so LINK mode is the
correct retreat, not a lazy one.

**The one exit: #1999's relocation.** Every deferred section unblocks on the
same work — moving the session state its commit path reads out of `run_chat`
and into core, the way `/markdown` (#2055), `/mode` (#2056), `compaction` and
`detail` (#2064, #2065) each moved one value. Those four are the worked
examples and the template: one owner, one writer, one resolver that owns the
precedence, read back through a function a pure `apply` can call.

**Scale, stated honestly.** Those four were single values. The Backends and
Permissions commit paths are a dozen apiece and include a re-resolution step,
so this is **a body of work larger than any slice in this train** — it is not a
PR14 cleanup item and should not be discovered as one. It is the difference
between "`/settings` has an index of links" and "`/settings` is the cockpit".

**What "done" looks like**, so the deferral is falsifiable rather than
open-ended:

1. The state each linked section's commit path reads lives in core, behind one
   writer and one resolver. **Posture: done (PR10c).** It was smaller than this
   ledger implied — `ActivePosture` is plain data over `Caveats`, and
   `build_posture` already took the skill loader as a CLOSURE, which is what
   let it move without dragging the skills path with it. The estimate, not the
   work, was what made it look like a project. What remains under (1) is the
   BACKENDS commit path — **and it is not #1999 either.**

   Named precisely, because "a dozen locals" is the symptom and the cause has
   an issue number. `newt-core/src/runtime.rs` already says it: the runtime
   snapshot *"does NOT yet own the mutation of those globals — the setters
   still live at their call sites; the snapshot is the read model. Widening it
   to own resolution end-to-end (moving `BackendChoice` into core, threading
   one snapshot through dispatch) is the remaining **#1139** step, tracked
   separately."*

   That is exactly what the Backends section needs, so:

   - the Backends row unblocks on **#1139**, not on #1999 — the posture (PR10c)
     was the last of #1999's items this train needed;
   - it is a **read-model-to-write-model** change across the resolution path,
     not "move a value into core behind one writer" — the shape every other
     relocation in this train had;
   - so it is genuinely out of scope for a slice here, and pretending otherwise
     is how a section lands by duplicating a commit path.

   Until #1139, Backends stays LINK, and that is the ledger working rather
   than failing.
2. `Body::Link` has no members left — a `Body` enum with one variant is the
   signal, and deleting the variant is the last commit of that work.
3. ~~`shell::section_applied` stops being `#[cfg(test)]`, because two hosted
   sections finally have outcomes to tell apart.~~ **Done in PR10b.** The
   Permissions section is hosted, so `settings_panel::run` asks whether SESSION
   applied rather than whether anything did. The first of the three markers to
   fall — and it fell to a **read-only** section rather than to the relocation,
   which is the correction above in miniature.

Until (1), a slice that *could* host a section but has not relocated its state
**must** take LINK mode and add a row above. Silently duplicating a commit path
to claim a section is the one outcome this ledger exists to prevent.

**Site-count honesty.** A shared `let slash_* =` binding survives until its *last* command dies, so a slice may only lower the pinned 21 when a real recount says so. Slices that actually free a site: PR3 (C2), PR6 (L2, L3), PR7 (C5/L6 partial), PR9 (C9 backend gate + model arms), PR10 (C1), PR11 (N1 becomes /nav's), PR14 (the rest). Other slices touch the `assert_eq!` only to reconfirm it.

| PR | content | ratchet / UAT reflection |
|---|---|---|
| **PR0** | this doc. Supersede `harness_config_panel.md` scope (carrying its five constraints); quote Q1/Q2/Q3 in place; record the amended deciding line and the four-part criterion | docs only; `docs_check.py` |
| **PR1** | **registry truthing + vocabulary.** Add `Surface::{Native,SectionAction,Retired}`; redefine the two surface ratchets onto `Surface::Slash`; count `Missing` across all surfaces; bidirectional field↔row and action↔row joins; retired-pointer resolution guard; the one declared truthing raise (probe reset et al.) and the two verified reclassifications with arguments | no surface change; declared `Missing` raise, itemized; mutation-proofed (stub the join → named test red) |
| **PR2** | **ghosts + lifecycle semantics.** Read chat.rs:4487-4504 *first*; register `/cd`, the lifecycle family (aliases only where behavior is proven identical), `inspect`; rewrite `/cd`'s `strip_prefix` into the counted shape | declared ratchet raise (growth is the plan); site pin edited in the same change; all new rows ship advertised |
| **PR3** | **/status fold** — 8 topics + `/docs`→`/help docs`; 9 rows become Retired | C2 dies → pin recount; golden + containment |
| **PR4** | Session fields A: `mode`, `markdown` | Missing −2; PTY grid +2 |
| **PR5** | Session fields B: `persona`, `prompt` (quoting preserved), `title` (carve-out ported) | Missing −3; OPERATOR-CALL checkpoint Q5 |
| **PR6** | `/resume` absorbs `/recall` + `/conversation` | L2/L3 die → recount; conversation ops parked, counted |
| **PR7** | Context section + splits (`/compress` action stays a verb, knobs become fields; `/spill detail`→field). **Precondition step included** | Missing −2; LINK-mode fallback declared |
| **PR8** | **the rich shell** — parent loop, one lease (`Shift` open, `Refuse`/`SuspendHolder` resize), index, filter; `/psyche` panel → Session section view with a zero-write retired redirect | no command changes; PTY acceptance for index + section entry; plain_scroller conditions enforced |
| **PR9** | **Backends section** — folds `/backends` `/model` `/models` view `/probe` `/setup` `/summarizer`. Setup auto-open dual-gated. **Post-command reload regression test** (chat.rs:6189 divergence) | Missing −3; big site recount; PTY backends grid |
| **PR10a/b/c** | **Permissions + MCP** — split by the 2026-09-05 operator call (§5.1): (a) build the choosers (#1979), (b) LINK rows in the index, (c) relocate (#1999) and host, `/posture` becomes a field | (a) no ratchet movement; (b) ledger rows LINK; (c) Missing −1 (posture), grants/reopen stay parked, C1 dies |
| **PR11** | **/nav** — register; 13 + `/search` + `/retrieval` retire to subverbs, **one help line each** | N1 becomes /nav's parser (recount, not removal); KNOWN_UNADVERTISED loses 4 |
| **PR12** | Crew section; `/roadmap` absorbs `/tree` and `/plan` (old rows quoted) | Missing −1 |
| **PR13** | Audit section — receipts viewer (`read_jsonl` + `is_intact`), loadout resolution, config dump | read-only; no ratchet moves |
| **PR-E1** | **event journal — the mechanism** (#2085): `MerkleNode`-chained record for grants, kills, reopens, note appends, compressions, conversation ops, plus the head ref and the tamper suite | no ratchet movement — the contract lands before any call site |
| **PR-E2** | **event journal — the wiring**: the six mutators call it; their rows go `Missing` → `Event` | Missing −6, itemized |
| **PR14a–d** | **window close, one release, four slices**: (a) absorbed fields migrate to `Native` rows, dispatch arms deleted; (b) shims deleted, Retired rows kept as permanent pointers; (c) navigator + lifecycle closes; (d) endgame ratchet drop | ≈16 commands / ≈22 tokens; sites ≤ 9; `KNOWN_UNADVERTISED` → empty; goldens + generated doc regenerated. Four PRs, one release: muscle memory breaks once, review stays one-step-per-PR |

**Deprecation window:** one full release cycle after PR11, all retirements closing together. High-frequency verbs (`/resume`, `/compress`, `/cd`, the navigator family) never answer "unknown" — their Retired rows are permanent.

---

## 6. Findings ledger — every FATAL and SERIOUS, resolved

| # | finding (lens) | resolution |
|---|---|---|
| F1 | Read family absorbed into browse-refusing sections (headless) | **Avoided.** `/status` stays a verb with 8 topics + `models`; §3.3 rule: reads print on a pipe, they never open. |
| F2 | `/remember` behind a plain modal dies on pipes (headless) | **Avoided.** `/remember` is an exception verb with its inline free-text tail. |
| F3 | Endgame row-death disarms `receipt_for` and panics guard :915 (provenance, feasibility) | **Fixed by the one table** (§4.1): absorbed rows become `Native`, keeping their Journal declaration; ratchets count `Surface::Slash` only. |
| F4 | `run_chat`-locals relocation unscheduled (feasibility) | **Fixed:** per-slice precondition gate + LINK-mode fallback (§5); locals-heavy performers stay verbs and need no relocation. |
| F5 | Mid-task cluster absorbed into a mid-turn-barred surface (ergonomics) | **Avoided.** `/status`, `/compress`, `/resume`, `/remember`, `/spill`, `/dock`, `/cd`, `/tab` all stay verbs by criterion 2. |
| F6 | Token graveyard: dead verbs answer "unknown" (ergonomics) | **Fixed:** `Surface::Retired{replacement}` is permanent pointer data with a no-dangling guard. |
| F7 | Q2 stamped "answered" while answering one reason of three (q2) | **Fixed:** §3.5 answers all three, and keeps the link concession as a live fallback. |
| S1 | Nine (or five) new `SettingValue` op variants: wrong record shape, journal-scope conflation, untagged minefield (provenance, feasibility, q2) | **Fixed:** zero new op variants. Operations park as counted `Missing` and go to the event journal (§4.4). |
| S2 | Section actions escape the ratchet when their rows die (provenance) | **Fixed:** `SectionAction` rows are counted rows with a bidirectional join to the section's action table. |
| S3 | `SETTINGS_NATIVE_FIELDS` is a second receipt authority; `Disposition::Section` breaks the :915 join (q2) | **Fixed:** one table, one lookup, one bidirectional join (§4.1). Neither a second table nor an unjoined disposition. |
| S4 | Reclassifying `/compress`, `/remember`, `/loadout` `Missing`→`None_` by argument is test-invisible laundering (provenance, q2) | **Fixed:** only rows *verified* to write nothing may reclassify, and each carries its argument here (`/memory`, `/loadout`). `/compress` and `/remember` stay counted. |
| S5 | Phantom `Missing` decrements booked against `None_` rows; a mutator registered read-only cannot be fixed without raising the ratchet (q2) | **Fixed:** one declared, itemized truthing raise in PR1 (§4.2). Honesty over a pretty number. |
| S6 | `/setup` fresh-box auto-open prompts on eval/wyvern paths (headless) | **Fixed:** dual-gated on TTY ∧ interactive origin; degrades to one plain line. |
| S7 | Discovery on a pipe can hang with no timeout or refusal (headless, all three) | **Fixed:** bounded discovery with an honest refusal naming what was unreachable; a named acceptance test. |
| S8 | `/nav` fold destroys palette discovery for 13 verbs (ergonomics) | **Fixed:** one `help_lines()` row per subverb; the corpus rule permits it and #2003 then covers them. |
| S9 | Free-text family has no headless story; `help_request` carve-out and quoted-template parsing lost (headless) | **Fixed:** §3.4 — carve-out and quoting explicitly ported to the deep links. |
| S10 | Post-command reload divergence (chat.rs:6189) changes behavior silently on re-routed commands (feasibility) | **Fixed:** PR9 carries an explicit regression test; every moved command decides it in its PR body. |
| S11 | `/dock` kill-switch demoted into a section (headless, ergonomics) | **Avoided.** `/dock` is an exception verb; peers are readable in Permissions *and* via the verb. |
| S12 | Dock kill and decision reopens stay unwitnessed for the whole train (provenance) | **Mitigated:** PR-E is sequenced before window close, not "someday"; until then the rows stay parked and counted. |
| S13 | Web `/settings` claimed free; `shell.rs` renders one Choice and `apply_and_record` is `pub(crate)` (feasibility, provenance) | **Refuted and parked** (§3.3). No web claim is made in this train. |
| S14 | Per-slice site-count reductions the mechanism cannot deliver (feasibility) | **Fixed:** §5's site-honesty paragraph names which slices free a site; others only reconfirm the pin. |
| S15 | `/spill` and `/tab` folds cost high-frequency reflexes; macOS Alt chords are broken (ergonomics) | **Avoided:** both stay verbs (OPERATOR-CALLs Q3, Q4). |
| S16 | `/status`/glance family spent to reach a rounder number (ergonomics) | **Avoided:** `/status` is an exception verb; `/models` folded as a `/status` topic *and* a section view. |
| S17 | PR13 big-bang close conflicts with one-step-per-PR (feasibility) | **Fixed:** PR14a–d, four slices in one release. |
| S18 | Conversation rename/delete receipt destination left as a coin flip (provenance) | **Fixed:** parked `Missing` rows with the event journal as the named destination; no invented store log. |
| S19 | `ControlKind::Text` unreachable in the rich widget (q2) | **Fixed:** §3.4 routes rich free text to the panel field editor. |
| S20 | `/recall` full-text conversation search inside a section contradicts the config-only cap (q2) | **Avoided:** `/recall` folds into `/resume`, an exception verb outside the shell. |
| m1 | Q1 citation inverted in all three designs | **Fixed:** §3.6 quotes the actual holding and supersedes it by argument. |
| m2 | `relocate` rejects `Shift` | **Fixed:** §3.3 — `Shift` to open, `Refuse`/`SuspendHolder` to resize. |
| m3 | `/start` semantics differ from `/new` (skips extraction, leaves the conversation open) | **Fixed:** PR2 reads the code before registering; aliases only where behavior is proven identical. |
| m4 | `via` and apply granularity undefined for shell edits | **Fixed:** §4.3 — `via = "/settings <section>.<field>"`, applied on commit. |

---

## 7. Open questions — operator only

| # | question | recommendation |
|---|---|---|
| **Q1** | `/nav`: fold the 13 navigator verbs + `/search` + `/retrieval` under one prefix, keep all 13 as verbs, or delete the family and let the model's tools serve the journey? | **Fold**, with one help line per subverb so discovery is not spent to buy the count. Rejecting it returns 13 rows → endgame ≈29 commands. Deleting is defensible only if you judge the deterministic zero-inference query journey dead. |
| **Q2** | `/dgx` — keep the verb, or fold fleet ops into the Backends section? | ~~**Keep.** It removes an entire unbuilt work item (modal progress rendering) and it is incident-speed on your daily-driver box.~~ **REVERSED by the operator (#3571): retire.** `/dgx` is a pointer to the `newt dgx` shell command, which already offers the same eight operations (`status`, `models`, `ps`, `warm`, `pull`, `rm`, `route`, `doctor`). Nothing is built under `/backends`. |
| **Q3** | `/tab` — keep the verb, or retire it to chords + palette? | **Keep** until a macOS-safe chord exists. `/detail` exists precisely because Option is a compose key; retiring `/tab` to a chord repeats the mistake that verb was created to fix. |
| **Q4** | `/spill` — keep the verb, or fold its views into `/transcript`? | **Keep.** Folding is new pager machinery for the same view, and it retrains a reflex used exactly while watching a run go wrong. |
| **Q5** | `/rename` → `/settings title`: is a conversation title a setting? | **ANSWERED (PR5): conversation metadata — `/rename` survives as a verb**, the alternative this row already named. Three reasons, in order of weight. (1) *Its state is a per-conversation DB row*, reached through `conversation_store` + `active_conversation_id` — two of the `run_chat` locals #1999 names, so absorbing it needs the full store relocation, not a slice-sized one. (2) *A title is not a session preference*: `~/.newt/receipts.jsonl` records what the operator set for the session, and every retitle of every conversation landing there conflates document metadata with settings. (3) §4.4 already routes conversation operations to the **event journal**, and a rename is one of them — absorbing it would put one conversation op in the settings journal while `list`/`restore`/`delete` wait for the other. The free-text carve-out was ported regardless, because `Text` fields need it. |
| **Q6** | Deprecation window length. | **One full release cycle** after PR11, all retirements closing together in PR14a–d — muscle memory breaks once, not thirteen times. |
| **Q7** | The event journal (PR-E): land it in-train, or accept ~10 parked `Missing` rows at the endgame? | **Land it before window close.** Without it the security kill-switch and #1749 decision reversals stay unwitnessed. Accepting the parked set is honest but leaves the highest-value provenance events recordless. |
| **Q8** | The PR1 truthing raise: approve a one-time, itemized increase to the receiptless-mutator count? | **Approve.** The alternative is a mutator that stays invisible because registering it would embarrass a number. |
| **Q9** | `/cd` — permanent exception verb, or shim-then-delete to `/settings cwd`? | **Permanent.** Shell reflex, one typed line, works on a pipe. |
| **Q10** | Is `/settings` allowed to show conversation *metadata* (titles, decision summaries) in Permissions/Audit, or does the config-only cap bar it? | **Metadata yes, content no** — that is the line I drew. A strict reading returns `/undo-lock` and the conversation ops to verbs (+2). |

---

## 8. Endgame numbers (declared, not aspirational)

- **Slash-dispatchable:** ≈16 commands / ≈22 tokens (13–18 / 18–26 depending on Q1–Q5), from 65 / 79.
- **Interception sites:** ≤ 9 (`help_request`, `dispatch_slash`, `/nav` parser, plus the surviving exception blocks) from 21 — exact number declared in PR14d.
- **Receiptless mutators:** rises once in PR1 (truthing), then falls to ≈10 parked run-state rows — or ≈0–2 if PR-E lands (Q7).
- **`KNOWN_UNADVERTISED`:** → empty.
- **Registry rows:** grow (fields + permanent pointers). That is the point: the *surface* shrinks while the *register* becomes complete for the first time.

---

## 9. Operator overlay — 2026-08-31/09-01 session

The synthesis above was produced before these operator statements. They are
authority, not input to be weighed, and they settle four of §7's questions.

**Named exception verbs.** Verbatim: *"I want a `/resume` I want a `/rename`
and I want a `/clear` or `/new` or `/end`."*

- `/resume` — already exception #6. Unchanged.
- `/rename` — **§7 Q5 is answered: `/rename` survives as a verb.** The table's
  Native-field row is overruled. Both may exist (the verb performing the
  rename, `/settings title` deep-linking to the same `apply_and_record`), but
  the verb is not a shim scheduled for deletion — the operator asked for it by
  name. PR5's OPERATOR-CALL checkpoint is resolved in advance.
- The conversation-boundary verb — the lifecycle family (§2, PR2) ships, and
  **the operator picks the name**: `/clear`, `/new`, or `/end`. PR2 reads
  `chat.rs:4487-4504` first and registers whichever is chosen as the primary
  token, the other two as aliases only where behaviour is proven identical.
  Naming note for that PR: `/clear` and `/new` read as "start fresh", `/end`
  reads as "stop here" — if they are two different acts, register two rows
  rather than three aliases of one.

**Key semantics are part of this surface contract.** As the verb count falls,
keys carry more of the interface. Three issues filed tonight are inputs to the
train, not separate concerns:

- **#2005 — Esc during a running turn must interrupt and return control.**
  Operator: *"I expect the ESC to eventually interrupt the agent's turn and
  return the control to me."* Today no Esc path interrupts a running turn.
  Sequence this **before** PR8's rich shell: the shell adds another Esc
  context, and adding contexts to an already-wrong key compounds the defect.
- **#2006 — vi mode must persist across editor remounts.** The reported
  "Esc toggles" is that: idle Esc is verified idempotent (INSERT→NORMAL, then
  no-op, live-tested on `bff1967c`), but `MountedEditor::new` starts INSERT on
  every mount, so NORMAL is silently lost at each prompt boundary. Vim's model:
  a submit is not a buffer close.
- **#2007 — `:help` is the vim help SYSTEM, not `/help`.** Docked navigable
  buffer, `Ctrl-]` tag-jump into the quick reference, `Ctrl-O`/`Ctrl-T` back,
  vi motions, `q`/Esc to close; content as data; reuse the existing jumplist.
  This is the editor teaching itself, and it is **exempt from the `/help`
  fold** — §2's `/docs`→`/help docs` row concerns the chat corpus only. The
  two must not be merged: `/help` lists commands, `:help` teaches the editor.

**What this changes in the numbers.** `/rename` stays a verb (+1 vs the
recommendation) and the lifecycle verb was already counted, so the endgame is
**≈17 commands** on the recommended answers to Q1–Q4, still from 65.

**Still operator-only** (§7, unanswered): Q1 `/nav` fold, Q2 `/dgx`, Q3 `/tab`,
Q4 `/spill`, Q6 deprecation-window length, Q7 event-journal sequencing, Q8 the
truthing raise, Q9 `/cd`, Q10 the metadata-vs-content line. Recommendations
stand as written; PR0 merges with them unanswered and PR1 does not start until
Q8 is answered.

Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 17:48 EST | Date: 2026-12-23
