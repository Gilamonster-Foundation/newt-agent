# Voice integration for Newt

This opt-in implementation targets the 0.10 development API. It builds on
the 0.9 workspace and NewtUI 0.2. [Run the launcher](../../newt-voice/README.md)
or embed the library with `default-features = false` in a graphical host.

## Ownership

| Component | Responsibility |
| --- | --- |
| `newt_core::speech::Model` | Copyable phase, hands-free and playback state. A view can serialize the snapshot. |
| `newt_core::speech::Voice` | One session controller. It owns media lifetime, draft delivery, approval defaults and rearming. |
| `newt_core::speech::Plugin` | Nonblocking listen, speak, interrupt and event polling. An interrupted operation can never complete into a later request. |
| `newt_voice::LocalVoice` | Direct Rust adapter to an agent-voice realtime conversation. The shared stack owns CPAL, VAD, Whisper and Piper. |
| Rich cockpit | NewtUI editor, key bindings, rendering, prompt readiness, focus and submission. |
| Newt session | Agent calls, conversation history, permission decisions and final-answer classification. |

The Rich launcher installs a factory once. Each presenter gets its own
controller and provider. A graphical client can instead create one
`Voice::new(Box::new(newt_voice::LocalVoice::default()))` for each active
conversation. Enter a Tokio runtime when starting media. The GUI can poll
from its event loop without using a terminal or any synthetic key events.

## Frontend contract

1. Render the snapshot from `model()`. Bind your own controls to
   `Action::Dictate`, `ToggleHandsFree`, `ToggleReplies` and `Stop`.
   Only offer microphone actions at an empty, focused main chat prompt.
2. Call `poll()` on the host event loop. A `Delivery::Draft` goes into the
   existing editable composer. A `Delivery::Submit` must still pass the
   host's current focus and command checks and the usual turn intake.
   Preserve the text for review if the host cannot accept it.
3. While a turn is in flight the microphone stays closed. Offer only a
   completed, permitted assistant response via `Reply::from_final` and
   `reply()`. Refuse tool output, aborted responses and ambiguous reasoning.
4. Call `prompt_ready()` only at a fresh, enabled prompt and after playback
   completes. A new manual edit, lost focus, tab change, confirmation, modal,
   or shutdown calls `stop()`. Stop disables hands-free capture.

```mermaid
stateDiagram-v2
    Idle --> Listening: explicit capture
    Listening --> Idle: review draft, silence or stop
    Listening --> Waiting: eligible hands-free submission
    Waiting --> Speaking: approved answer and playback enabled
    Idle --> Speaking: approved answer and playback enabled
    Speaking --> Waiting: playback done and hands-free enabled
    Speaking --> Idle: playback done or stop
    Waiting --> Listening: fresh chat prompt
    Listening --> Failed: media error
    Speaking --> Failed: media error
    Failed --> Listening: explicit retry
```

## Routing and provenance

Only `InputSurface::read_chat` marks an ordinary conversation prompt.
`read_line` also serves commands. Approval and clarification requests have
their own routes. A voice transfer never answers those requests or queues
a prompt while another turn owns the session. The presenter rechecks the
editor and uses `MountedEditor` paste plus `Presenter::accept_line` for an
approved submission. See [the presenter adapter](../../newt-tui/src/cockpit/presenter_voice.rs).

Audio buffers, voice state, intermediate transcripts and playback have
session lifetime. The integration adds no durable file, content identifier,
digest or alternate history writer. The existing acceptance path records
submitted input. A resumed conversation follows the existing
[`load_verified` and `verify_chain` checks](../../newt-core/src/store/turn_chain.rs).
Interrupting retires undelivered results. It cannot undo an accepted turn.
The host's normal cancellation rules apply after acceptance.

## Scope

The [longer-term speech proposal](speech-pipeline.md) also describes streaming
frames, capability-scoped media devices, speech scheduling, resampling and
transport. This adapter supports bounded local utterances and final replies.
It offers no background wake word, overlapping capture and playback, or
remote device control. A plugin runs as trusted in-process host code.
The regular workspace has no dependency on the sibling native models or
agent-voice checkout. The isolated launcher follows the existing newt-mesh
packaging pattern until those dependencies are available on the registry.
