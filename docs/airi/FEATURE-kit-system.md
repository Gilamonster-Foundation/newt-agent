# Unified kits remain distribution research

AIRI's `src/shared/kit.ts` suggested one place to discover skills, tools,
plugins and MCP servers. That helps operators inspect a mixed installation.
Newt already has a model-support catalog in `newt-core/src/kit.rs` and bundle
configuration. Its composition rules cannot establish who may run a tool.
Compare the [kit proposal](../design/kit-system.md) and
[command plugin design](../design/command_plugin_runtime.md).

## Decisions to separate

| Stage | Evidence or boundary |
| --- | --- |
| Discovery | List inert metadata without loading code or granting access. |
| Installation | Explicitly stage bounded files with no activation hooks. |
| Identity | Use existing content-addressable structured manifest and raw artifact identities. A name or version alone is ambiguous. |
| Provenance | Check the pinned artifact against existing supply-chain verification and trusted publisher policy. A digest alone proves no publisher. |
| Configuration | Validate declared settings and keep secrets in host-managed references. |
| Activation | Require an explicit lifecycle owner and validated dependencies. |
| Authorization | Bridle mediates each operation under the running principal's attenuated grant. Discovery and installation confer nothing. |
| Revocation | Block further use, cancel affected work, drain resources and invalidate stale offers even if files remain installed. |

Defer a unified registry, package manager and plugin ABI. Revisit [#1737](https://github.com/Gilamonster-Foundation/newt-agent/issues/1737)
when [scopes](FEATURE-module-scopes.md) demonstrate teardown and attenuation,
an actual distribution case exceeds bundles, and review covers update,
rollback, provenance failure and revocation during use. Independent of the
[UI roadmap](ROADMAP-airi-integration.md).
