# AIRI lessons for Newt's multi-client roadmap

**Decision for [#3820](https://github.com/Gilamonster-Foundation/newt-agent/issues/3820)** — Generalize AIRI's panel idea into a declarative
group of content and interactions for one selected session. A new client should
join that session with zero changes to harness reasoning or execution.

[PR #3462](https://github.com/Gilamonster-Foundation/newt-agent/pull/3462) records research and direction only.
See the [proposal index and provenance](FEATURES.md) for the independent stream
proposal, lifecycle work, deferred kits and optional AIRI adapter.

## Starting point

At main revision `b3b6e153`, the [Newt Markup decision](../decisions/newt_markup_interaction_architecture.md)
and closed [#1803](https://github.com/Gilamonster-Foundation/newt-agent/issues/1803) and [#1876](https://github.com/Gilamonster-Foundation/newt-agent/issues/1876) already give us a semantic interaction
and common controller. The [HTMX application](../decisions/newt_web_htmx.md)
exists. AIRI integration is unnecessary to build either surface. The gap is
a bounded, recoverable presentation of a task across clients.

**No implementation or prototyping before v0.9.0 ships.** Preserve the
terminal work in [#3804](https://github.com/Gilamonster-Foundation/newt-agent/issues/3804). Use [#315](https://github.com/Gilamonster-Foundation/newt-agent/issues/315) and [#317](https://github.com/Gilamonster-Foundation/newt-agent/issues/317) for Phase 16
attachment, stream and cancellation semantics. Neither issue gates the local
prototype. The [mobile design](../design/mesh-remote-control-mobile-app.md)
covers a broader deployment.

## Evidence gates for v0.10.0

The [panel proposal](FEATURE-tui-panel-system.md) describes candidate mechanics.
Each child below owns its scope, acceptance tests and exclusions.

| Gate | Requires | Evidence to proceed |
| --- | --- | --- |
| M1 [#3822](https://github.com/Gilamonster-Foundation/newt-agent/issues/3822) | Release gate only | Record the semantic panel boundary and fixture. |
| M2 [#3823](https://github.com/Gilamonster-Foundation/newt-agent/issues/3823) | M1 | Project one simulated task into a minimal panel. |
| M3 [#3824](https://github.com/Gilamonster-Foundation/newt-agent/issues/3824) | M2 | Render the task fixture through NewtUI. |
| M4 [#3825](https://github.com/Gilamonster-Foundation/newt-agent/issues/3825) | M2, parallel with M3 | Render the task fixture through HTML and HTMX. |
| M5 [#3826](https://github.com/Gilamonster-Foundation/newt-agent/issues/3826) | M2, integrate M3 and M4 before exit | Recover a selected session across disconnects. |
| M6 [#3827](https://github.com/Gilamonster-Foundation/newt-agent/issues/3827) | M3, M4 and M5 | Exercise the shared task in native Android Compose. |
| M7 [#3828](https://github.com/Gilamonster-Foundation/newt-agent/issues/3828) | M3 through M6 | Verify cross-client behavior and mediated actions. |

### One walking skeleton

After M1, drive M2 headlessly. Start one simulated build session, show its task
panel, append output and advance progress. Pause for a harness-issued choice
to continue or stop. Resolve through the controller, check authority at use,
and display completion or refusal. Reattach and recover the final state.
Record both branches as shared fixtures before adding native views.

M3 and M4 exercise the same trace. M5 repeats it across disconnects in both
clients before M6 tries Android. M7 compares ordered content, stable identities,
available interactions, decisions and effects at each checkpoint. A missing
control on an authorized capable client or an extra one on an observer fails
the comparison. Native navigation, layout and drafts may differ.

Stop and revise the projection if a client needs its own execution path.
Measure snapshot cost and replay retention before adding complexity. Keep
provider normalization, module hosting, package installation, companion
features and production remote access outside these gates.
