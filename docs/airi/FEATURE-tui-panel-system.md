# Semantic panels for one Newt session

**Adopt the grouping idea in [#3820](https://github.com/Gilamonster-Foundation/newt-agent/issues/3820).**
The mechanics below are proposed for [M1 review](ROADMAP-airi-integration.md).
AIRI's Vue panel registration let multiple surfaces display related state.
Retain the association between a task, its output and its controls. Leave
iframes, executable plugins and arbitrary layout programs behind.

The [earlier pane proposal](../design/tui-panel-system.md) concerns local
surfaces. [#1736](https://github.com/Gilamonster-Foundation/newt-agent/issues/1736) already displaced a separate
panel crate. The TUI's config-panel outcome describes closing a local view.
Closing a view cannot resolve a pending harness decision.

## Ownership decision to test

| Home | Dependency evidence and tradeoff |
| --- | --- |
| Extend [NewtUI](https://github.com/Gilamonster-Foundation/newtui) directly | Its 0.2 default core has zero dependencies. Component, Flow and View support headless terminal tests. Layout documents, editor and Ratatui are optional. Session schema dependencies would compromise that leaf or force every adapter through terminal concepts. |
| Add a neutral member to the NewtUI workspace | Preserves the leaf and could share layout primitives. It would split protocol review and releases across repositories before a second application needs those primitives. |
| Use Newt's existing shared protocol crate | Prefer `newt-interaction` for reusable semantics. Its dependency guard excludes application and renderer dependencies. Core, policy and TUI already depend on it. Keep session projection in the host and promote only demonstrably shared gaps. |

Use the [Newt Markup model](../decisions/newt_markup_interaction_architecture.md)
and existing schemas first. Preserve immutable InteractionDefinition, host
InteractionInstance and typed Response. Keep the controller responsible for
validation and resolution. No Ratatui, DOM, Android, transport or provider
types in the semantic layer. No new crate or wire encoding is approved.

## From execution to a view and back

The harness owns task and session state. A host adapter selects authorized
events and projects a bounded semantic tree. Views render it and return typed
intent to the controller. The harness independently mediates execution.
This projection can be local. A separate network service is unnecessary.

- Rust terminal views map groups to NewtUI and Ratatui where available.
  Preserve Stream, Docked, Framed and plain pipe behavior. Use native keyboard
  navigation and readable Markdown fallback.
- [Web](../decisions/newt_web_htmx.md) already serves HTML, SSE and HTMX forms.
  Render escaped fragments on the server. Preserve origin and CSRF checks.
  Keep [docking](../decisions/newt_web_docking.md) single-writer rules.
  Mesh dock list, mirror and enqueue operations do not constitute a live
  decision channel. An injected prompt cannot answer an approval.
- Kotlin and Jetpack Compose consume filtered structured data from a local
  fixture or bounded development adapter. Use accessible native controls,
  labels, touch navigation and announcements. Keep layout, focus, scroll and
  drafts local on every platform.
- Agent Mesh supplies peer identity and transport when applicable. Agent
  Frame tracks derivation and provenance of knowledge. Neither decides whether
  an operation may execute. Future adapters reuse the same intent path.

## Minimal vocabulary

Start with one task panel, ordered streaming text, progress with a textual
status and a single host-issued typed choice with labeled actions. Render
the result as status text. Reuse existing controls where available.

Consider nested containers and collapsible details for long tool summaries,
structured rich text, code and diffs for review, tables and lists for results,
notifications for background changes and forms with input fields for multiple
values only when a real client needs them. Approval requests always require
trusted presentation, even when visually rendered as ordinary buttons.

## Identity, ordering and recovery

- Scope every node to the selected SessionId. Reuse host task and instance
  identity plus stable semantic slots and ControlId within the parent. Never
  identify a node by list position, title or changing text. Preserve canonical
  ContentId for immutable records via content-addressable. Identical content
  can occur twice. A nonce locates an instance and carries no authority.
- Create children under one existing parent in explicit order. Retain identity
  on updates and advance the affected component revision monotonically.
  Keep interaction Revision distinct from display updates. Replace incompatible
  nodes with fresh identities, retire old controls and remove subtrees
  atomically. Reject cycles, duplicate siblings and obsolete revisions.
- Prefer a complete filtered snapshot with a version and cursor on attach.
  Repeated snapshots are simple but copy growing output. Stream ordered text
  appends and progress or state replacements between snapshots. Avoid generic
  patches. Capture state and cursor at the same boundary.
- On reconnect recheck audience and authority. Replay contiguous retained
  changes strictly after the cursor for the same session and visibility.
  Ignore duplicates. On gaps, mismatched base revision, changed audience or
  eviction discard stale state and resnapshot. Never merge obsolete controls.
  Test convergence against a fresh snapshot and measure bytes and latency.
- The Phase 16 OutputChunk turn and sequence describe output only. Main's
  session source flags the multi-attach model as unused in production.
  M1 must find a live ordering source covering decision changes too before
  settling cursor semantics. Do not assume durable replay.
- Bound total nodes, depth, bytes per node and snapshot, retained history,
  update rate and per-client queues before allocation. M1 records budgets
  from fixture sizes. Test each limit and one over. Coalesce progress,
  truncate visible history with notice and resnapshot slow consumers.
  Use existing presentation downgrade rules for unknown components. Show
  inert fallback text and withhold actions when required semantics are lost.

## Approval provenance and authority

Treat model content and all client identifiers as untrusted. A model can
imitate approval wording and appearance. Render such text inertly outside
reserved, accessible host chrome. Only a live host-published instance with
verified provenance over a trusted path may populate that chrome. Derive its
principal, operation, scope and choices from host state. Preserve separation
through serialization, fragment updates and replay. If provenance cannot be
verified, withhold controls and require a trusted surface.

Filter secrets, private reasoning, inaccessible resources and unavailable
actions before remote serialization, including snapshots and replay. Bind
intent to the authenticated principal, session, permitted driver or responder,
instance, current revision and offered option. Revalidate policy, expiry,
revocation and cancellation at submission. Use existing idempotency and
resolution machinery to accept once, return the prior permitted result for
an identical retry and reject conflicts. Observers cannot mutate state.

The harness and Agent Bridle Gate check actual operations against current
capabilities at use. An accepted response cannot widen a grant. No renderer
can execute arbitrary commands or bypass this check. Conformance requires
zero effects from stale, forged or replayed offers and at most one authorized
effect under competing submissions.
