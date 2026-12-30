# newt-tty

Self-contained terminal-line primitives for the Newt-Agent workspace,
extracted from `newt_core::tty` (step 9.7 of the core-boundary refinement).

This crate holds only the tty building blocks that do **not** depend on
newt-core — no markup, lifecycle, progress, or config surface:

| module    | what it owns |
|-----------|--------------|
| `width`   | the ONE display-column measurement model (`ch_width`, `str_width`, `wrap_line`) |
| `caps`    | the ONE terminal-line ownership gate (`LineCaps`, `protocol_mode`, `enter_protocol_mode`) |
| `frames`  | the ONE braille spinner frame set and `format_spinner` |

The entangled adapters — the arbiter, modal prompts, the progress sink,
theming, widgets, raw mode — stay in `newt_core::tty`, which depends on this
crate and re-exports these modules, so every `newt_core::tty::*` call site
keeps working unchanged.

## Relationship to newt-core

`newt_core::tty` is the runtime adapter layer: it owns the process-wide
arbiter singleton, the spinner ticker, and the prompt/lease machinery, and
draws its primitives through this crate. Nothing here may acquire a
dependency on newt-core.

## Development

This crate is part of the Gilamonster-Foundation newt-agent workspace. Run
the workspace gate from the repository root:

```sh
cargo check -p newt-tty
cargo test -p newt-tty
```

## License

Licensed under the same terms as the surrounding workspace (see the root
`LICENSE`).