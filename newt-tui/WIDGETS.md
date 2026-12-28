# Terminal widget catalog

Use this map to find the renderer and the code that handles an action.
It covers the terminal client. NewtUI 0.2.1 supplies the components named in
backticks. Newt paints them with its theme and keeps the session, permission
checks, persistence and terminal lifetime.

## Where a window lives

| Surface | NewtUI part | Newt host |
| --- | --- | --- |
| Docked and experimental Framed sessions | [Session frame](assets/session.yaml), `Runtime`, `Pin` | [Session](src/cockpit/session/mod.rs) binds the banner, history, plan and prompt. [Presentation](src/presentation.rs) chooses Stream on limited terminals. |
| Settings and command windows | [Dialog](assets/window.yaml), `Dialog`, `Projection`, `ModalSize` | [Panel driver](src/panel.rs) owns input until close. A Framed session lends the window [rows inside its frame](../docs/decisions/framed_terminal.md#blocking-windows). Elsewhere a saved alternate screen gives an operator window room to move, and an inline window stays inside the granted rows. |
| Pending choices and clarifications | Parent placement on an `Accordion` item, modal focus, draggable title, resize grip | [Window](src/modal/window.rs) binds one live occurrence for the duration of a request. A Framed session lends it rows inside its frame where it can. Otherwise it takes rows under the transcript, or a saved alternate screen when the operator's own command asks at the idle prompt. Folding preserves the pending question. In a Docked or Framed session that gives all but one of its rows back to the transcript, unless the request has an alternate screen. Esc dismisses it. Enter on a folded item reopens it. |
| Decision buttons | `Dialog` with `ResponseLayout` and `ResponsePage` | [Preferences](src/settings_form.rs) choose the style and arrangement. [Button layout](src/modal/window.rs) measures captions and shares the hit targets with [rendering](src/modal/window/paint.rs). Page controls keep the request open. |
| Content, editor, preview and key hint | [Interior frame](assets/modal.yaml), `input`, `host`, `status` | [Regions](src/modal/layout.rs) keeps the controls visible as space runs out. [Paint](src/modal/window/paint.rs) uses the same rectangles as pointer input. |
| Answered or dismissed items | History accordion and read-only detail | [Decision history](src/session_history/decisions.rs) retains a bounded question excerpt for single choices and clarifications in the live-spill cockpit. No answer, option ID, note, file evidence or edit field is stored by this view. Expired entries lose their disclosure control. |

A pending dialog uses a trusted, temporary runtime. The session file selected
by `NEWT_TUI_LAYOUT` cannot add responses, move a permission request to a
background control or change its default. The presenter lends the terminal to
the active request. Historical entries have no answer channel. The outcome
“response submitted” says what happened at the keyboard or mouse. The harness
reports the actual result separately.

## Settings and other panels

All of these screens use the dialog above, NewtUI `Key` and `Flow`, and
[panel hit testing](src/panel/pointer.rs). A section click opens it. A row
click in a section selects it. Only a visible dial arrow changes a value.
The same keyboard handlers receive both kinds of input.

| Entry | Renderer | What the host still does |
| --- | --- | --- |
| `/settings` | [Shell](src/shell.rs) | Filter and enter sections. Session, Audit, Themes and Inference run inside the index. Permissions, Backends, MCP and Workspaces return to chat for their workflows. |
| Session | [Session dials](src/settings_panel.rs) use NewtUI `SettingsPanel` and `Setting` | [Field](src/settings_form.rs) supplies the choices, bounds and current values. Enter stages the changes for validation and receipts. Esc restores the last applied draft. |
| Audit and Inference | [Lines](src/lines_panel.rs) | Show receipts or the [resolved model limits](src/inference_panel.rs). The session fetches the data. |
| Themes | [Theme panel](src/theme_panel.rs) | Preview roles, colors and attributes. Apply or save the theme explicitly. |
| Permissions and `/permissions` | [Permission panel](src/permissions_panel.rs) | [Permission workflow](src/permission_workflow.rs) handles the active defaults, scope, confirmation and persistence. |
| OCAP audit | [Grant list](src/ocap_audit_panel.rs) | [Audit](src/ocap_audit.rs) identifies a grant and its holders. Removal needs a separate confirmation. |
| Backends and `/backends` | [Backend chooser and form](src/backend_panel.rs) | Edit endpoint, model and credential references. The chooser owns discovery, save and delete callbacks. |
| `/model` | [Model list](src/models_panel.rs) | Choose a scope, inspect residency and fit, review load and unload operations. Group and model lists expose their full scroll range. |
| MCP and `/mcp` | [MCP panel](src/mcp_panel.rs) | Browse sources, servers, tools and schemas. [Manager](src/mcp_manager.rs) handles the requested action. Source headings and notices are display rows. |
| `/psyche` | [Persona dials](src/config_panel.rs) | Project overrides, inherited defaults, personality and shepherding. Validate persona saves. This module also paints the shared label, value and annotation columns. |
| Tools | [Tool exposure](src/tools_panel.rs) | Select a preset and tools. Apply the read-only clamp in the harness. |
| System prompt components | [Components](src/components_panel.rs) | Assemble the visible components and return the selection to [the form](src/prompt_components_form.rs). |
| Runbook tools | [Runbook panel](src/runbook_panel.rs) | Select tool levels. [Runbook setup](src/runbook_setup.rs) also provides a numbered text workflow. |

## Requests and viewers

| Interaction | NewtUI part and host | Result |
| --- | --- | --- |
| Single choice, plan confirmation, permission request, local answer during a web wait | [Interaction view](src/interaction_view.rs) binds offered choices to `Dialog` responses. [Permissions](src/permissions.rs) supplies the IDs and scopes. | A visible button returns an offered ID. A clipped button previews its scope first. Closing, losing input and submitting stay distinct. |
| Command, previous output and proposed plan | [Review data](src/interaction_view/terminal/details.rs) supplies the title, key, initial state and lines for each [section](src/reading/sections.rs). NewtUI `Accordion` and `FoldRow` provide independent disclosures inside the decision window. | F2 toggles the command or plan. F3 toggles prior output. Page keys scroll the review and Shift with a page key scrolls history. The selected answer stays put. |
| Text and secret fields | The same window hosts [an embedded editor](src/rich_input/field.rs) for visible text and a masked reader for secrets. | A submitted answer goes to its caller. Secrets have no editable history. |
| Clarification batch | [Clarification modal](src/clarification_modal.rs) keeps wrapped options, marks, answer and key hint together. | Select, mark, type or return to discussion. Scrolling leaves the draft intact. |
| Script and Git loop review | [Interaction view](src/interaction_view.rs) and the read-only viewer | F4 inspects. Tab compares script and command. [Related files](src/approval_files.rs) uses a rooted file handle on supported systems. Closing the viewer returns to the pending decision. |
| Transcript, completed output, line viewer | [Pager](src/transcript_pager.rs) projects read-only content with `Dialog` and NewtUI `Scrollbar` on each overflowing axis. | Scroll, search or unfold an entry. Closing returns control to the session. |
| Workspace access, MCP registration and login, seat selection and skills | [Workspaces](src/workspace_settings.rs), [MCP forms](src/mcp_auth_panel.rs), [seats](src/seat_picker.rs) and [skills](src/skills_form.rs) supply questions to their caller. | Chat can present typed interactions through the window. Standalone or plain callers keep their text prompts. The caller owns review and write actions. |

## Session widgets

| Part | Current implementation | Candidate for further reuse |
| --- | --- | --- |
| Logo, splash, initialization, connection and progress | [Brand](src/brand.rs), [splash](src/splash.rs), [startup](src/cockpit/presenter_startup.rs) and [banner](src/cockpit/session/banner.rs) supply text and colors to the session status and history. | Keep transient setup output separate from the pinned status and archived startup detail. |
| History, plan steps, tool summaries and prompt previews | [Session actions](src/cockpit/session/actions.rs) and [plan](src/cockpit/session/plan.rs) use `Accordion`. [Folds](src/cockpit/folds.rs) use `FoldList`. [Scrollback](src/cockpit/presenter_scrollback.rs) uses `Scrollbar`. | Keep native scrollback and retained history tied to the same entries. With `--mono`, plan and prompt controls use `>` and `v`. The text you typed keeps its original characters. |
| Composer, identity, activity, message and status | [Composer frame](assets/composer.yaml) and [projection](src/rich_input/composer.rs) | Host slots still supply colors, busy state and session actions. |
| Draft, inline text, command line and modes | [Editor adapter](src/rich_input/editor.rs) uses `editor::Editor` for Emacs, Nano and Vi. [Prefix keys](assets/prefix_keys.toml) and [Escape handling](assets/esc_ladder.toml) belong to Newt. | Use the same embedded field for additional visible form inputs. |
| Slash menu, bang history, list and filter cursors | [Palette](src/palette.rs), [commands](src/rich_input/command.rs) and [list cursor](src/list_cursor.rs) | `Picker` for single lists and `CompoundPicker` for dependent choices. Preserve existing completion and cancellation keys. |
| Specialized dials and checkboxes | Persona, backend, theme and tool panels interpret their own row values. | `Dialer` for bounded values. Preserve inherited values and typed edit fields. |
| Tab strip and active session | [Tab bar](src/tab_bar.rs), [tabs](src/tabs.rs) and [switching](src/tab_switch.rs) | `DocTabs` for presentation. Session lifetime and draft ownership remain with Newt. |
| Agents, flock status and external panes | [Agent list](src/agent_list.rs), [flock view](src/flock_view.rs), [flock requests](src/flock_ui.rs), [pane control](src/herdr_panes.rs) and [approval watcher](src/approve.rs) | A `Picker` can present agent rows. Target discovery, authority and stop commands belong to the host. |
| Live output, completed spills and change previews | [Spill state](src/spill_view.rs), [live renderer](src/live_spill.rs), [archive](src/completed_spill.rs) and [file change display](../newt-core/src/agentic/file_change_display.rs) use retained output and NewtUI diff rows. | `LinkedPanes` for a future paired review. Preserve search, scroll position, retention limits and file access checks. |
| Colors, gutters, shortcuts and links | [Theme](src/theme.rs), [scrollbar](src/scrollbar.rs), [panel controls](src/panel_controls.rs) and [terminal links](src/terminal_hyperlink.rs) | Keep host palette and bindings independent of geometry. |

## Session and member state

The [session view](src/session_view.rs) carries the model, endpoint,
context budget and title together. Stream uses the active model in prompt
templates. Docked and experimental Framed show the same update in the
footer. The session chooses the backend and resolves the context.

The [member list](src/session_view/members.rs) reads snapshots and sends
operator requests. Selecting a durable member addresses its inbox by id.
Model selection and member launches stay with the session. A flock is the
member group, herding is the control skill and the shepherd is the reasoning
lead. Each row keeps its own member and model identity. The view makes no
assumption that the members share a vendor or run on the same machine.

Follow [#3574](https://github.com/Gilamonster-Foundation/newt-agent/issues/3574)
for flock and external panes and [#3788](https://github.com/Gilamonster-Foundation/newt-agent/issues/3788)
for multi-model delegation. The two directions of Rig integration are in
[#3666](https://github.com/Gilamonster-Foundation/newt-agent/issues/3666)
and [#3683](https://github.com/Gilamonster-Foundation/newt-agent/issues/3683).

## Commands and fallback

The [slash registry](src/slash_registry.rs) is the executable inventory for
names, aliases, retired spellings, settings fields, section actions and
receipts. The [session](src/chat/session/slash.rs) routes each command to
its handler. Check the registry for an individual spelling before adding a
new shortcut.

| Family | Top-level commands |
| --- | --- |
| Help, preferences and exit | `/help`, `/settings`, `/vi`, `/setup`, `/status`, `/workspace`, `/exit` |
| Models and tuning | `/backends`, `/model`, `/probe`, `/psyche`, `/mode`, `/persona` |
| Session and history | `/new`, `/restart`, `/resume`, `/rename`, `/tab`, `/cd`, `/context`, `/compress`, `/discuss`, `/transcript`, `/spill` |
| Access and coordination | `/permissions`, `/ocap`, `/mcp`, `/flock`, `/dock`, `/herdr`, `/devops` |
| Notes, navigation and planning | `/remember`, `/search`, `/nav`, `/roadmap` |

The [first-run wizard](src/wizard.rs), [setup operator](src/setup/operator.rs),
[provisioning status](src/setup_tui.rs), [plain input](src/lean_input.rs)
and [external prompt editing](src/system_prompt_edit.rs) have their own
terminal contracts. Stream, piped and headless clients do not need a Rich
window to resolve an interaction. Their existing policy and input handling
remain authoritative.

## Verification

Exercise the [permission fixture](src/interaction_view/terminal/decision_tests.rs),
[window projection](src/modal/window/tests.rs), [panel clicks](src/panel/pointer/tests.rs)
and [timeline disclosures](src/cockpit/session/actions_test/landmarks.rs).
The [Lean model](../formal/NewtInteraction/Terminal.lean) specifies the reading
and approval rules. The [presenter tests](src/cockpit/presenter_terminal_laws.rs)
and the permission fixture replay the same [cases](../formal/NewtInteraction/terminal.tsv).
The [terminal tests](src/interaction_view_pty_test.rs) also check resize,
suspension, restoration and return to the draft on a real pseudo-terminal.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:17 EST | Date: 2026-12-27
