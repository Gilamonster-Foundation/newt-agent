# newt-router

Use `Router::classify` to choose a tier for a prompt. Newt checks the
configured providers in order for one that supports the tier.

```rust
use newt_router::{Router, Tier};

let result = Router::new().classify_detailed("review this diff");
assert_eq!(result.tier, Tier::Review);
```

The four tiers are `Fast`, `Standard`, `Complex` and `Review`.
`classify_detailed` also returns a confidence score and the reasons for
the choice. Use `Router::with_override` to select a fixed tier.

Licensed under Apache-2.0.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:45 EST | Date: 2026-12-29
