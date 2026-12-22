# Streaming response categoriser as an independent adapter

AIRI's `createStreamingCategorizer` tracked annotations across token boundaries.
This can keep partial delimiters out of visible text. Newt already has
`ThinkFilter` and `split_reasoning` in `newt-core/src/reasoning.rs`.
Follow [#1735](https://github.com/Gilamonster-Foundation/newt-agent/issues/1735) and the [normalized stream proposal](../design/streaming-response-categoriser.md).
Prefer typed provider events. Limit tag interpretation to compatibility
paths where fixtures show a gap.

## Evidence required before adoption

- For any partition of identical input bytes, compare the ordered event
  sequence after coalescing adjacent text of the same kind. Require the
  same content, diagnostics and terminal state as a single input buffer.
  Incrementally decode UTF-8, retaining incomplete code points across reads.
  Use one deterministic policy for invalid bytes and truncated sequences.
- Bound undecided bytes, delimiter length, nesting and queued output.
  Apply backpressure and stream committed text. On overflow or malformed
  syntax, downgrade public fragments to inert text and suppress unresolved
  private spans. Avoid reinterpreting already emitted output.
- At end of stream flush safe text once, report incomplete spans and finish.
  On cancellation drop pending fragments, release buffers and forbid later
  emissions. Test both terminal operations twice.
- Property-test all split points for small fixtures and randomized partitions
  for long streams. Fuzz arbitrary bytes, nesting, limits and interruption.
  Check deterministic output, termination, memory bounds and no private leaks.

Model annotations remain untrusted data. Only the harness can report a tool
execution or issue a decision. The [panel projection](FEATURE-tui-panel-system.md)
can consume permitted text today and later accept normalized segments through
the same path. No parser dependency for v0.10.0.
