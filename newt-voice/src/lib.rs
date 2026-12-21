//! Direct, in-process Newt voice adapter. One media session per controller.
use agent_voice::realtime::{self, RealtimeConversation};
use agent_voice::VoiceSettings;
use anyhow::Result;
use newt_core::speech::{Event, Plugin};

/// A GUI can attach this adapter directly to newt_core::speech::Voice.
#[derive(Default)]
pub struct LocalVoice {
    conversation: Option<RealtimeConversation>,
}

impl LocalVoice {
    pub fn new(conversation: RealtimeConversation) -> Self {
        Self {
            conversation: Some(conversation),
        }
    }

    fn session(&mut self) -> Result<&mut RealtimeConversation> {
        Ok(match &mut self.conversation {
            Some(session) => session,
            slot @ None => slot.insert(RealtimeConversation::local(VoiceSettings::load()?)),
        })
    }
}

impl Plugin for LocalVoice {
    fn listen(&mut self) -> Result<()> {
        self.session()?.listen()
    }

    fn speak(&mut self, text: &str) -> Result<()> {
        self.session()?.speak(text)
    }

    fn interrupt(&mut self) {
        if let Some(session) = &mut self.conversation {
            session.interrupt();
        }
    }

    fn poll(&mut self) -> Option<Result<Event>> {
        self.conversation.as_mut()?.try_event().map(|result| {
            result.map(|event| match event {
                realtime::Event::Transcript(text) => Event::Transcript(text),
                realtime::Event::PlaybackFinished => Event::PlaybackFinished,
            })
        })
    }
}

/// Register the native provider once. No device is touched until requested.
#[cfg(all(unix, feature = "terminal"))]
pub fn install() -> Result<()> {
    newt_tui::speech::install(|| Box::<LocalVoice>::default())
}

#[cfg(all(not(unix), feature = "terminal"))]
pub fn install() -> Result<()> {
    anyhow::bail!("The Newt speech launcher requires the Unix Rich cockpit")
}
