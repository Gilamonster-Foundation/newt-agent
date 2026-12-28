-- NewtInteraction — machine-checked models of the A3 renderer-neutral
-- interaction protocol (epic #1803): the response-validation kernel behind
-- `newt-interaction/src/binding.rs`. See `spec/behavior-map.toml`
-- (`BHV-INTERACTION-00x`) and `spec/tla/InteractionLifecycle.tla`.
import NewtInteraction.Binding
import NewtInteraction.TerminalCases

-- The Rust tests consume the same cases even on machines without Lean.
#guard NewtInteraction.Terminal.witnesses == include_str "NewtInteraction/terminal.tsv"
