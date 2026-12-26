# AIRI research index

The [roadmap](ROADMAP-airi-integration.md) records release decisions. These notes
compare the [original import](https://github.com/Gilamonster-Foundation/newt-agent/tree/93b27f00102a2d24de9382bc0e248eebc435d02d/docs/airi)
from the workspace mirror with Newt's later design work. The import preserves
the full examples, proposed APIs and historical estimates. Its AIRI source
names are research notes, without a pinned upstream revision.

| Lesson | Disposition | Existing work |
| --- | --- | --- |
| [Composable panels](FEATURE-tui-panel-system.md) | Adopt as semantic groups for one task | [Pane research](../design/tui-panel-system.md), [#3820](https://github.com/Gilamonster-Foundation/newt-agent/issues/3820) |
| [Categorized output](FEATURE-streaming-response-categoriser.md) | Independent stream proposal | [Normalized events](../design/streaming-response-categoriser.md), [#1735](https://github.com/Gilamonster-Foundation/newt-agent/issues/1735) |
| [Module scopes](FEATURE-module-scopes.md) | Reconcile with harness ownership | [Principal and grant](../design/module-scopes.md), [#1737](https://github.com/Gilamonster-Foundation/newt-agent/issues/1737) |
| [Unified kits](FEATURE-kit-system.md) | Defer distribution | [Package research](../design/kit-system.md), [#1737](https://github.com/Gilamonster-Foundation/newt-agent/issues/1737) |
| Direct AIRI client | Optional future adapter | Reconsider only after independent clients pass conformance |

The companion work in [#1734](https://github.com/Gilamonster-Foundation/newt-agent/issues/1734) has separate goals. Sharing a milestone
does not make speech, desktop hosting or a package ecosystem dependencies of
the multi-client work.
