# newt-voice

An optional Rust adapter between [agent-voice](https://github.com/Gilamonster-Foundation/agent-voice)
and a Newt conversation. The launcher runs the normal Newt CLI with a local
speech provider installed. The library also works without the terminal feature.

This is a proposed 0.10 API built on the 0.9 development tree. The path
dependencies accept 0.9 and 0.10. Recheck compatibility against the released
0.10 crates when available. The Rich view uses NewtUI 0.2.

## Try it

Check out `newt-agent` and [`agent-voice`](https://github.com/Gilamonster-Foundation/agent-voice)
under the same parent directory. The adapter uses the
[realtime voice controller](https://github.com/Gilamonster-Foundation/agent-voice/blob/main/docs/FRONTENDS.md)
from that sibling checkout. Install
the [native dependencies and local models](https://github.com/Gilamonster-Foundation/agent-voice#build)
first. The bundled launcher supports the Unix Rich cockpit. From Newt's root,
run the following commands in an interactive terminal.

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo build --locked --manifest-path newt-voice/Cargo.toml
NEWT_FOOTER=on "$CARGO_TARGET_DIR/debug/newt-voice"
```

Piper needs a target directory named `target`. The launcher includes the AST
and live-spill features. Add `--features embedded` for the embedded model
backend. The regular Newt build, plain input, pipes, per-turn editor and
protocol servers remain independent of the speech provider.

| Key at an empty chat prompt | Effect |
| --- | --- |
| F8 | Dictate one utterance. Review and edit the draft, then press Enter to send. Press F8 again to stop recording. |
| F9 | Opt into hands-free prompts for this session. Press F9 again to stop. |
| F10 | Toggle playback of eligible final replies. Playback starts disabled. |
| Esc | Interrupt active media. Typing or pasting also takes priority over capture. |

The session never starts recording on launch. The first request loads the
local services. Use headphones for hands-free operation. Capture waits for
playback and a fresh chat prompt. Switching to another interaction stops
automatic capture. Switching conversations resets both voice toggles
and discards pending audio results. Where the terminal reports focus changes,
leaving the window stops voice activity and disarms hands-free capture.
Silence, errors and ambiguous input require a manual
restart. Slash commands, shell escapes, exit words and multiline utterances
require review. Only approved prompts enter the configured Newt backend, which
may be remote. Normal Newt retention and permission settings apply.

Copy [speech.toml](../newt-tui/assets/speech.toml) and set
`NEWT_VOICE_CONTROLS` to its path. Each `[[control]]` entry sets a key,
action and visible labels. Entries appear in document order. Keep the
`dictate` entry and remove the two toggles for a review-only view.
The `[status]` table supplies the changing capture and playback labels.
Use `AGENT_VOICE_CONFIG` for the shared voice settings. For example, set
`export AGENT_VOICE_CONFIG="$PWD/../agent-voice/examples/lessac-low.toml"`
when the smaller English voice is installed.
The terminal view owns layout, shortcuts and focus.
See the [host contract](../docs/design/voice-integration.md) for a GUI client.

## Verify

```sh
cargo test --locked -p newt-core --lib --features speech speech::
cargo test --locked -p newt-tui --lib --features speech,live-spill speech::
cargo test --locked -p newt-tui --lib --features speech,live-spill voice_composer_keeps -- --ignored
cargo test --locked --manifest-path newt-voice/Cargo.toml --no-default-features --test adapter
```

The optional file test expects a mono WAV saying “The voice plugin is ready for
review.” Generate one with Piper or supply an existing file.

```sh
export NEWT_VOICE_TEST_WAV="$CARGO_TARGET_DIR/voice-test.wav"
cargo run --manifest-path ../agent-voice/Cargo.toml -p agent-voice-tts --example say_to_wav -- \
  "The voice plugin is ready for review." "$NEWT_VOICE_TEST_WAV"
cargo test --locked --manifest-path newt-voice/Cargo.toml --no-default-features \
  --test adapter -- --include-ignored
```

### Exercise the actual composer without a microphone

The [file example](examples/voice_replay.rs) substitutes one recording for
the microphone. It runs the regular launcher, composer and plugin. Use the
WAV from the previous step and a matching English Piper voice. The test
enables F10, drives F8, checks for new requests during review and editing,
then submits once. It verifies the exact approved text at the mock provider
and waits for Piper to finish the reply WAV. The test profile links to the
local models. Its temporary files disappear on exit.

```sh
# On Linux use "$HOME/.local/share/agent-voice/models" for the default data path.
export NEWT_VOICE_TEST_MODELS="$HOME/Library/Application Support/agent-voice/models"
export NEWT_VOICE_REPLAY_BIN="$CARGO_TARGET_DIR/debug/examples/voice_replay"
cargo build --locked --manifest-path newt-voice/Cargo.toml --example voice_replay
cargo test --locked -p newt-agent --no-default-features --features speech,live-spill,ast \
  --test terminal_exit_pty voice_replay_reviews -- --ignored
```

## License

Apache-2.0. Voice models have separate licenses.
