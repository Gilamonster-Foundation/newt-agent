//! Drive the same Newt controller a GUI would use, without a terminal.
use agent_voice::{
    realtime::{Media, RealtimeConversation},
    wav, AudioBuffer, Stt, TranscribeService, VoiceSettings,
};
use anyhow::{ensure, Result};
use newt_core::speech::{Action, Delivery, Phase, Voice};
use newt_voice::LocalVoice;
use std::{sync::Arc, time::Duration};

struct Fixture(Option<AudioBuffer>);

#[async_trait::async_trait]
impl Media for Fixture {
    async fn listen(&self) -> Result<String> {
        match &self.0 {
            Some(clip) => self.transcribe(clip.clone()).await,
            None => Ok("Example draft".into()),
        }
    }

    async fn transcribe(&self, audio: AudioBuffer) -> Result<String> {
        let stt = TranscribeService::new(VoiceSettings::load()?.stt)?;
        let result = stt.transcribe(audio).await;
        ensure!(result.success, "local STT failed");
        Ok(result.transcript)
    }

    async fn speak(&self, _: &str) -> Result<()> {
        panic!("review must not trigger playback");
    }
}

async fn review(media: Fixture) -> Result<String> {
    let adapter = LocalVoice::new(RealtimeConversation::new(Arc::new(media)));
    let mut voice = Voice::new(Box::new(adapter));
    voice.dispatch(Action::Dictate);
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match voice.poll() {
                Some(Delivery::Draft(text)) => return Ok(text),
                Some(Delivery::Submit(_)) => anyhow::bail!("unreviewed prompt submitted"),
                None => ensure!(
                    voice.model().phase != Phase::Failed,
                    "voice operation failed"
                ),
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?
}

#[tokio::test]
async fn direct_adapter_delivers_an_editable_draft() -> Result<()> {
    assert_eq!(review(Fixture(None)).await?, "Example draft");
    Ok(())
}

#[tokio::test]
#[ignore = "requires NEWT_VOICE_TEST_WAV and a local Whisper model"]
async fn review_a_local_voice_file() -> Result<()> {
    let clip = wav::read(std::io::BufReader::new(std::fs::File::open(
        std::env::var_os("NEWT_VOICE_TEST_WAV").expect("set NEWT_VOICE_TEST_WAV"),
    )?))?;
    let draft = review(Fixture(Some(clip))).await?;
    assert_eq!(
        draft.trim_end_matches('.').to_lowercase(),
        "the voice plugin is ready for review"
    );
    Ok(())
}
