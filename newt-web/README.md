# newt-web

`newt-web` is newt-agent's server-rendered HTMX cockpit. It composes the
published `TurnDriver` and `ConversationStore` seams; it does not own a second
agent loop.

Conversation output is canonical GFM Markdown. The TUI projects that source to
ANSI, while newt-web projects it to sanitized HTML. Fenced `mermaid` blocks are
drawn on the server as sanitized SVG; a diagram that cannot be drawn is shown
as its source. The front end has no JavaScript build step.

Run the development server:

```sh
cargo run --manifest-path newt-web/Cargo.toml
```

It listens on `127.0.0.1:8880` by default. See
[`docs/decisions/newt_web_htmx.md`](../docs/decisions/newt_web_htmx.md) for the
auth and deployment posture; a non-loopback deployment must sit behind the
configured gate.

### Follow a local session

Choose **attach** to watch a running session. A mirror cannot send
prompts. An operator can still answer a decision that the owning
session explicitly offered to the web.

To grant injection, compare the hub key and words printed by the
running newt-web process with the approval prompt. Use the local hub
key in the same operator configuration as newt-web.

```sh
newt dock approve --pubkey HUB_PUBLIC_KEY --label local-web --scope mirror-inject
```

Open a fresh follow after approving. Existing mirrors stay read only.
Revocation also stops submissions from tabs that were already open.

## Headless acceptance

The Playwright harness starts a real newt-web process, a local simulated Ollama
boundary, and headless Chromium. BAT checks the Markdown enhancement contract;
UAT drives a complete prompt/reply/Mermaid flow at a phone viewport.

```sh
cd newt-web
npm ci
npx playwright install chromium
npm run test:bat
npm run test:uat
```

BAT gates pull requests and `main`; both BAT and UAT gate `release/**` branches.
The workflow can also run either tier through `workflow_dispatch`.

Licensed under Apache-2.0.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 08:33 EST | Date: 2026-12-26
