# Helm and the read-only Lookout

**Decision for [#2611](https://github.com/Gilamonster-Foundation/newt-agent/issues/2611)**

The issue defines the work. The inventory at `796ea3ece` establishes
what the implementation already supports.

## Decision

Helm should answer three questions. What are my workers doing? Which
ones need me? What evidence supports that assessment?

**Lookout** shows the workers and the records behind each assessment.
Opening Lookout grants no control. The operator can still visit each
worker directly. **Dock** is the existing connection between hosts.
**Shakedown** names the browser exercises with simulated backends.

Follow the [one authority floor](agent_line_architecture.md). Keep a
single writer for each conversation. Read the existing session store,
interaction offers and journals at the point of use. Keep the same driver,
scheduler decisions, agent loop, context management and identity. Add no
orchestrator, background monitor or evidence store. A link to an existing
panel leaves Lookout and that panel enforces its own permissions.

## Inventory before the change

Paths and lines refer to the inventory revision above.

| Surface | Mechanism | Gap |
| --- | --- | --- |
| Local web | `newt-web/src/agents.rs:22,39,79,123,235` provides snapshots, scratch pumps and follow tabs. `newt-web/src/main.rs:190–215,346,786,844` gates browser routes, polls one attached offer and lists conversations. | No combined attention view. A follow tab can still submit a prompt at `main.rs:314` and renders an input at `shell.rs:515–529`. |
| Ownership | `newt-core/src/store/liveness.rs:70,113,126,140,149` claims, releases and checks owners. `newt-core/src/store.rs:832,1096` loads inside a workspace and lists across them. `newt-core/src/interaction_offer.rs:78,216` exposes the oldest open offer. | A stale heartbeat leaves the worker's state unknown. Keep the store's own liveness judgment. |
| Dock | `newt-core/src/dock_registry.rs:41` defines mirror and injection grants. `newt-mesh/src/dock.rs:147–185,705–738` provides session listing, transcript and injection. `newt-web/src/dock.rs:52,198,260,343,438` supports direct dial and host uplink. | Peer attention and tool events are absent. The client loses error classes. The HTTP prototype lacks the mesh approval gate. |
| Evidence | `agent-frame/src/event.rs:31` distinguishes origins. `newt-core/src/attempts.rs:50` identifies attempts. `newt-core/src/roadmap_eval.rs:158` checks objective state. Event, permission and denial journals already exist. | No session view joins these records. Operators can disable the event journal at `newt-core/src/event_journal.rs:395`. Absence of a record leaves the question open. |
| ACP worker | `newt-acp-worker/src/server.rs:266–288,382` offers a dispatch RPC with its own method names and a fixed capability reply. `newt-core/src/agentic/driver.rs:630,679` can poll and cancel a turn. | No ACP cancellation lifecycle. This worker does not implement the full IDE protocol. |

Host-initiated uplinks have landed since the earlier inventory. See
[Dock K8](newt_web_docking.md). Reuse the same client in either direction.
The old scheduler crate has retired. Plans continue through shepherd.

## Rules and their tests

The Authority Register v1.0 supplies the laws below. Each row names
the test that protects it and the step that introduces it.

| Rule | Applicable laws | Regression test |
| --- | --- | --- |
| I1. Observation cannot confer control. Use `DockScope::Mirror` until a grant permits more. | AUTH-01 fail closed, AUTH-02 attenuate, AUTH-03 human grant, AUTH-05 one vocabulary | Existing `a_mirror_scope_caller_can_read_but_never_inject`. C3 adds `a_follow_tab_cannot_send_a_prompt`. |
| I2. Only an objective check can establish verification. Preserve the origin and record id of every claim. | AUTH-06 typed states, AUTH-07 content identity, AUTH-08 immutable history, AUTH-10 observable decisions | C2 adds `a_worker_report_cannot_verify_itself`. |
| I3. Keep cancellation requested until a terminal result arrives. | AUTH-06 typed states, AUTH-10 observable decisions | C5 adds `cancel_waits_for_observed_termination`. |
| I4. Lost contact leaves state unknown. Never repeat a mutation automatically. | AUTH-01 fail closed, AUTH-06 typed states, AUTH-10 observable decisions | C1 adds `stale_ownership_is_unknown`. C4 adds `a_lost_reply_never_retries_inject`. |
| I5. Each advertised capability requires a demonstrated implementation. | AUTH-02 attenuate, AUTH-05 one vocabulary, AUTH-10 observable decisions | C5 adds `initialize_matches_supported_methods` with a fixture in `spec/`. |

## What an operator can try today

Run these commands from the repository root with the agent-mesh checkout
beside this checkout. Both web and mesh have independent manifests. A
workspace coverage pass only exercises the core projection.

### Start a scratch agent and follow a local conversation

1. Run `cargo run --manifest-path newt-web/Cargo.toml` and open
   [the local page](http://127.0.0.1:8880/). Keep the listener on loopback.
2. Choose **+ new scratch agent**. Set a name, a working local backend
   URL, a model it serves and a test workspace. Choose **spawn** and send
   a short question. The response appears in the agent's tab.
3. Start a separate, persistent `newt` conversation under the same user.
   Send one message there. In **your sessions**, choose **attach** for
   that conversation. Send another message in the terminal and watch
   the tab update. The terminal retains ownership. The tab starts
   read-only unless the operator approved this hub for injection.
4. Choose **Lookout** or open [the worker roster](http://127.0.0.1:8880/workers).
   A pending decision links to the session that owns the offer. The
   **Why** panel distinguishes a worker’s account from the harness
   record and shows the source id beside each statement.

An ordinary follow has no prompt form. To grant injection, follow the
[signed approval steps](../../newt-web/README.md#follow-a-local-session).
Open a fresh follow after granting approval. Revocation takes effect on
the next submission. The original session can separately offer a
decision to the web. Lookout itself cannot answer it.

### See two Dock instances mirror a conversation

Run the loopback exercise with disposable identities and a temporary
store. It starts a peer and a hub, checks that the peer's live session
appears and reads its transcript. The fixture also exercises one
explicitly granted injection into that temporary session. The second
command checks the narrower mirror grant separately.

```sh
cargo test --manifest-path newt-mesh/Cargo.toml --lib dock_lifecycle_over_loopback_mesh -- --ignored --nocapture
cargo test --manifest-path newt-mesh/Cargo.toml --lib a_mirror_scope_caller_can_read_but_never_inject
cargo test --manifest-path newt-mesh/Cargo.toml --lib docked_host_serves_its_hub_over_an_uplink_and_accepts_no_inbound -- --ignored
```

### Run Shakedown

```sh
cd newt-web
npm ci
npx playwright install chromium
npm run test:bat
npm run test:uat
```

The harness starts a local server, a simulated model and headless
Chromium. The mobile exercise sends a prompt and checks the rendered
reply and diagram. A real backend or another machine is unnecessary.

### Observe an ACP cancellation

The worker accepts [ACP v1 text prompts](https://agentclientprotocol.com/protocol/prompt-turn).
The [contract fixture](../../spec/acp-v1.json) shows an exchange.
Use an absolute workspace directory and the session id returned by
`session/new`. A `session/cancel` notification requests cancellation.
The original prompt gets its stop reason when the turn actually ends.
The client may receive a final text update before a normal stop.

Open Lookout and refresh **Recent ACP activity**. Each status cites the
existing event journal. A long cancellation stays pending while the
turn driver waits for its worker. Each state contains only the session
id and the observation. Prompt text and replies stay out of the journal.
An absent journal or broken chain cannot confirm termination.

If you set `NEWT_WEB_STATE_DIR`, explicitly point both the worker and
newt-web to the same `NEWT_EVENT_JOURNAL` file to see activity there.
An empty journal setting disables this view. The older coding commands
use separate sessions and keep their own dispatch contract.

```sh
cargo test -p newt-acp-worker --test acp_tests initialize_matches_supported_methods
cargo test -p newt-acp-worker --test acp_v1
```

## Evidence and limits

| Status | Scope | Gate |
| --- | --- | --- |
| Verified | Local liveness and attention, read-only follows, signed grants and revocation, cited turn and offer evidence, typed Dock outcomes, ACP cancellation states and journal checks | Core, standalone web and mesh tests, ACP contract tests. The direct and uplink transport exercises use loopback and disposable identities. |
| Simulated | Shakedown checks Lookout links, Markdown, diagrams and the mobile prompt flow. The ACP fixture holds an inference job open until the test releases it. | `newt-web/tests/headless/cockpit.spec.mjs` and `newt-acp-worker/tests/acp_v1.rs` |
| Unsupported | Untrusted remote workers, submissions from Lookout, automatic acceptance of proposals, remote cancellation over Dock, HTTP evidence, OpenAB, a terminal twin and full IDE compatibility | Untrusted workers remain blocked on `b1-os-isolation`. ACP text sessions cannot run tools or accept MCP servers. A local exercise makes no deployment or external adapter claim. |

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:18 EST | Date: 2026-12-26
