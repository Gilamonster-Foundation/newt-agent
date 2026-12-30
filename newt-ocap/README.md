# newt-ocap

Pure, dependency-light OCAP security primitives for the Newt-Agent workspace,
extracted from `newt_core::ocap` (step 9.7 of the core-boundary refinement).

This crate holds only the OCAP building blocks that do **not** depend on
newt-core's runtime — no confined executor, no TLS session state, no broker,
no host probes:

| module       | what it owns |
|--------------|--------------|
| `verification` | the `Verification` result, the `FailClosed` refusal, and the `require` gate primitive |
| `b1`         | the `B1Property` set — backend-neutral b1-os-isolation security properties |
| `disclosure` | the by-VALUE `DisclosureFilter` redaction primitive and its re-encoding model |
| `sod`        | separation-of-duties: proposer/worker distinctness (`proposer_distinct`, `verify_sod`); the disabled `auto_apply_policy` gate is owned by `newt_core::ocap` |
| `guarantee`  | the `Guarantee` / `Achieved` / `PlatformCeiling` achieved-security model |

The runtime half — the live verifiers (`verify_b1`, `verify_disclosure_gate`,
`verify_fs_object_bound`, …), the thread-local session disclosure filter, the
`RuntimeEvidence` / `SecurityReport` assembly, and the credential broker — stays
in `newt_core::ocap`, which depends on this crate and re-exports these types, so
every `newt_core::ocap::*` call site keeps working unchanged.

## Relationship to newt-core

`newt_core::ocap` is the runtime enforcement layer: it owns the per-session
verifiers, the TLS-scoped disclosure filter, and the broker, and builds its
result types from this crate. Nothing here may acquire a dependency on
newt-core, and nothing here performs I/O or probes the host — every type is
pure data or pure logic, so the fail-closed gates stay testable in isolation.

## Development

This crate is part of the Gilamonster-Foundation newt-agent workspace. Run the
workspace gate from the repository root:

```sh
cargo check -p newt-ocap
cargo test -p newt-ocap
```

## License

Licensed under the same terms as the surrounding workspace (see the root
`LICENSE`).