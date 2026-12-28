# Runtime admission of isolated requests

A host can approve one HTTPS request for one isolated Linux process.
An ordinary shell, an unrelated turn or a remote peer cannot use that
approval. The [deviation register](../security/ocap-deviations.md) tracks
these boundaries separately (#749, #1599).

The v0.9.0 acceptance check covers Linux. It uses a real isolated
process, a synthetic credential and a mock HTTPS transport. It verifies
one decision without contacting a service. Windows named-pipe isolation
remains [open](../security/ocap-deviations.md#local-deputy-egress).

## 1. Authority

The effective grant is the intersection of what the operator approved
and what the current route can enforce. The [runtime
verifier](../../newt-core/src/ocap.rs) checks the properties in
`B1Property::REQUIRED`. It describes missing evidence on refusal.

`verify_b1()` has no live isolated request. It always returns `Absent`.
Even a working disclosure filter can satisfy only that one property.
The generic entry points `seed_live_credential` and
`admit_untrusted_remote` remain disabled. A historical receipt never
unlocks either gate.

## 2. Execution routes

| Route | What it can establish |
|---|---|
| Denied-network Linux shell, confined stdio MCP and ordinary confined executor | Direct and local socket denial. Anonymous stream and sequenced-packet pairs support internal communication. |
| Linux private build | Isolated loopback on successful setup. Setup failure selects denial. Both cases deny host Unix sockets. |
| Isolated Linux broker session | A bounded request and reply on dedicated pipes for one process. The child has no socket authority. |
| Other targets and builds without confinement | No admission through the isolated broker. The existing platform-specific policies for ordinary work still apply. |

Bridle supplies an exclusive borrow of a live isolated session. The
[broker](../../newt-core/src/ocap/broker/session.rs) checks it again after
name resolution and credential lookup, and before returning a status.
The session supplies filesystem, network, environment, descriptor and
process lifetime restrictions. An unsupported setup must refuse. An
availability check on the machine cannot establish any of these properties
for a particular child.

## 3. Disclosure filtering

Install a session disclosure guard on the executor thread. It must
redact its registered values, including the exact synthetic or scoped
credential selected by this request. The service checks the live guard
again after asynchronous work. An absent, empty or unrelated filter
stops the operation. The broker filters the fixed reply and withholds it
if the text changes. Headers, response bodies and transport diagnostics
never enter the child reply.

## 4. One approved HTTPS GET

The trusted host calls
[`serve_approved_get`](../../newt-core/src/ocap/broker.rs) with an
isolated session, one operator-approved URL, a non-secret credential
label, a fresh effective grant for this operation, a host-only audit
directory and a credential resolver. This is a host library API. It
does not install a general-purpose proxy or add an interactive command.

1. The child sends one label. The host checks the label and its request
   content ID, the session, the live filter, the destination, the call
   allowance and grant generation.
2. The host records its intent before DNS or credential lookup.
   [Address screening](../../newt-core/src/web_fetch/broker.rs) uses the
   system resolver, excludes private addresses and pins the result. The
   client disables redirects, retries and ambient proxies.
3. Only the host resolves the scoped value. The [dispatch
   check](../../newt-core/src/ocap/broker/session.rs) accounts for every
   required property before the host sends the authorized GET. A
   successful response permits the fixed reply `ok`.
4. After a successful child exit the [journal](../../newt-core/src/ocap/broker/audit.rs)
   records completion against the intent. It stores content IDs for the
   approval, request and fence, plus the outcome. Invalid history stops
   further use. Cancellation can leave an unresolved intent. A failed or
   missing completion does not establish that no request was sent.

The [integration fixture](../../newt-core/src/ocap/broker/session_tests.rs)
uses a native child and an in-memory request sink. Its token is synthetic.
It checks the authorization boundary without exercising a live service.

## 5. Separation of duties (`sod-proposer-not-worker`)

Policy promotion still needs human approval bound to the lowered
`Caveats` hash. Automatic application requires an independent proposer
identity and a review that accounts for worker influence on observations.
The existing `verify_sod()` gate continues to refuse automatic promotion.

Ordinary process grants, dependency fetching and remote admission retain
their own approval requirements. A successful broker request says
nothing about another executable or an operator-supplied workflow script.

## 6. Validation

Run `just ocap-check` to check the register, guarded sites and the
unreachability of the generic entry points. Run
`cargo test -p newt-core --lib -- ocap::` to check admission, disclosure
and the isolated-session contract. The supported Linux test also
requires the corresponding kernel facilities. Use
`cargo test -p newt-policy --test netguard_egress_deny` for the helper's
network policy and `cargo test -p newt-core --test af_unix_deputy --test net_guard_executor`
for the ordinary Linux executor routes.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:44 EST | Date: 2026-12-27
