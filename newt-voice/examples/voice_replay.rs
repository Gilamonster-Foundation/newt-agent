//! Run the real Rich composer with one prerecorded utterance and no devices.
//! The media port can be replaced independently of Newt's submission policy.
#[cfg(unix)]
mod replay {
    use agent_voice::{
        realtime::{Media, RealtimeConversation},
        wav, AudioBuffer, Stt, TranscribeService, Tts, TtsService, VoiceSettings,
    };
    use anyhow::{ensure, Result};
    use std::{
        fs::File,
        io::BufReader,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
    };

    #[derive(Default)]
    struct Files {
        used: AtomicBool,
    }

    #[async_trait::async_trait]
    impl Media for Files {
        async fn listen(&self) -> Result<String> {
            if self.used.swap(true, Ordering::AcqRel) {
                return Ok(String::new());
            }
            let path = std::env::var("NEWT_VOICE_TEST_WAV")?;
            let audio =
                tokio::task::spawn_blocking(move || wav::read(BufReader::new(File::open(path)?)))
                    .await??;
            self.transcribe(audio).await
        }

        async fn transcribe(&self, audio: AudioBuffer) -> Result<String> {
            let service = TranscribeService::new(VoiceSettings::load()?.stt)?;
            let result = service.transcribe(audio).await;
            ensure!(result.success, "local transcription failed");
            Ok(result.transcript)
        }

        async fn speak(&self, text: &str) -> Result<()> {
            let output = std::env::var("NEWT_VOICE_TEST_REPLY")?;
            let tts = TtsService::new(VoiceSettings::load()?.tts)?;
            let audio = tts.synthesize(text).await?;
            tokio::task::spawn_blocking(move || {
                wav::write(std::io::BufWriter::new(File::create_new(output)?), &audio)
            })
            .await?
        }
    }

    pub fn install() -> Result<()> {
        newt_tui::speech::install(|| {
            let session = RealtimeConversation::new(Arc::new(Files::default()));
            Box::new(newt_voice::LocalVoice::new(session))
        })
    }
}

#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    newt_cli::run_with(replay::install)
}

#[cfg(not(unix))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("This example needs the Unix Rich cockpit")
}
