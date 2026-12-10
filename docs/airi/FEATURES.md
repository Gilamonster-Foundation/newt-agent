# Feature Proposals Index

This directory contains feature proposals for Newt/Gilamonster inspired by patterns from the Airi desktop app. Each proposal is self-contained and does not reference Airi directly.

## Proposals

| Document | Feature | Target Crates | Priority |
|----------|---------|---------------|----------|
| [FEATURE-kit-system.md](FEATURE-kit-system.md) | **Unified Capability Registry** — typed registry for skills, tools, MCP, plugins with remote-callable policies | `newt-kit` (new), adapters for `newt-skills`, `newt-tools`, `newt-mcp-*`, `plugins-protocol` | **P0** — Foundation for all others |
| [FEATURE-module-scopes.md](FEATURE-module-scopes.md) | **Agent Module Isolation** — per-agent module boundaries with kit scope, permissions, resource budgets, lifecycle | `newt-module` (new), `gilamonster-agent` integration | **P0** — Enables matrix architecture |
| [FEATURE-tui-panel-system.md](FEATURE-tui-panel-system.md) | **TUI Dashboard Panel System** — plugin UI contributions (tabs, drawers, modals) for `newt-web`/`gilamonster-web` | `newt-panel` (new), `newt-web`, `gilamonster-web` | **P1** — Dashboard extensibility |
| [FEATURE-streaming-response-categoriser.md](FEATURE-streaming-response-categoriser.md) | **Streaming Response Categoriser** — incremental tag extraction, TTS filtering, reasoning/artifact separation | `newt-response-tags` (new), `newt-inference`, `newt-tui`, `newt-web` | **P1** — UX for streaming responses |

## Suggested Implementation Order

```mermaid
graph TD
    A[newt-kit] --> B[newt-module]
    A --> C[newt-panel]
    A --> D[newt-response-tags]
    B --> E[gilamonster-agent matrix modules]
    C --> F[newt-web TUI dashboard]
    C --> G[gilamonster-web dashboard]
    D --> H[newt-inference integration]
    D --> I[newt-tui reasoning panel]
    D --> J[newt-web streaming display]
```

### Phase 1: Foundation (Weeks 1-4)
1. **`newt-kit`** — Core registry, manifest, permissions, builtin/dynamic loading
2. **Adapters** — Migrate `newt-skills`, `newt-tools`, `newt-mcp-*` to kit adapters

### Phase 2: Module Runtime (Weeks 3-6)
3. **`newt-module`** — ModuleSpec, scoped registry, mailbox, resource accounting
4. **`gilamonster-agent` integration** — AgentSpec → ModuleSpec, matrix role → kit tags

### Phase 3: Streaming UX (Weeks 4-8)
5. **`newt-response-tags`** — Streaming categoriser, TTS filter, artifact extraction
6. **`newt-inference` integration** — `CategorisedStream` wrapper
7. **TUI/Web panels** — Live reasoning display, artifact widgets

### Phase 4: Dashboard (Weeks 6-10)
8. **`newt-panel`** — Panel manifest, message bus, host traits
9. **`newt-web` TUI host** — Ratatui layout, tabs/drawers/modals
10. **`gilamonster-web` host** — Leptos/Solid implementation
11. **Matrix panels** — Agent status, task flow, resource usage

## Cross-Cutting Concerns

| Concern | Approach |
|---------|----------|
| **Serialization** | All manifests use `serde` + JSON Schema for validation |
| **Testing** | Each crate: unit tests + integration tests with test kits/modules/panels |
| **CLI** | `newt kit`, `newt module`, `newt panel` subcommands |
| **Config** | TOML config with per-provider/per-role overrides |
| **Observability** | Structured logging + metrics (prometheus) in each crate |

## Migration Strategy

- **No breaking changes** to existing crates in Phase 1-2
- **Adapters first** — old APIs delegate to new kit/module system
- **Feature flags** — `kit-system`, `module-scopes`, `panel-system`, `streaming-tags`
- **Gradual rollout** — Enable per-agent, per-kit, per-panel

## Related Work (Internal)

- `newt-core::reasoning::split_reasoning` → replaced by `newt-response-tags`
- `newt-skills` skill registry → becomes kit adapter
- `plugins-protocol` → becomes kit adapter + panel contributor
- `newt-mesh` — transports kit calls, module mailbox, panel bus events

## Next Steps

1. **Review & prioritize** — Team discussion on P0 vs P1
2. **RFC process** — Each P0 feature gets RFC in `rfcs/`
3. **Prototype** — Spike `newt-kit` + one adapter in a branch
4. **Benchmarks** — Streaming categoriser throughput vs current
5. **Design review** — Panel system TUI/Web parity assessment