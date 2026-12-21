use super::*;
use crate::cockpit::test_tty::TestTty;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use newt_core::speech::{Event as VoiceEvent, Phase as VoicePhase, Plugin, Reply};

#[derive(Default)]
struct Fake(Option<VoiceEvent>);

impl Plugin for Fake {
    fn listen(&mut self) -> anyhow::Result<()> {
        self.0 = Some(VoiceEvent::Transcript("review this".into()));
        Ok(())
    }

    fn speak(&mut self, text: &str) -> anyhow::Result<()> {
        assert_eq!(text, "Finished.");
        self.0 = Some(VoiceEvent::PlaybackFinished);
        Ok(())
    }

    fn interrupt(&mut self) {
        self.0 = None;
    }
    fn poll(&mut self) -> Option<anyhow::Result<VoiceEvent>> {
        self.0.take().map(Ok)
    }
}

#[test]
#[ignore = "real-PTY acceptance tier"]
fn voice_composer_keeps_typed_and_dictated_input_separate() {
    crate::interaction_view_pty_test::drive_cockpit_case("voice_composer");
}

pub(crate) fn composer_case() {
    let _tty = TestTty::install();
    crate::speech::install(|| Box::<Fake>::default()).unwrap();
    let mut cockpit = Presenter::open(RichSurface::new(None).unwrap()).unwrap();
    let press = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    let ask = |cockpit: &mut Presenter, chat| {
        let (reply, read) = std::sync::mpsc::sync_channel(1);
        let prompt = String::new();
        let req = if chat {
            SurfaceRequest::ReadChat {
                prompt,
                reply,
                conversation: "first".into(),
            }
        } else {
            SurfaceRequest::ReadLine { prompt, reply }
        };
        cockpit.handle_request(req).unwrap();
        read
    };
    let state = |p: &Presenter| p.voice.as_ref().unwrap().controller.model();

    let read = ask(&mut cockpit, true);
    cockpit.on_event(press(KeyCode::F(8))).unwrap();
    assert_eq!(state(&cockpit).phase, VoicePhase::Listening);
    cockpit.pump_voice().unwrap();
    cockpit.draw().unwrap();
    assert_eq!(cockpit.editor.draft(), "review this");
    assert!(read.try_recv().is_err());
    cockpit.on_event(press(KeyCode::F(9))).unwrap();
    assert!(!state(&cockpit).hands_free);
    cockpit.on_event(press(KeyCode::Enter)).unwrap();
    assert!(matches!(read.try_recv(), Ok(Ok(ReadOutcome::Line(text))) if text == "review this"));

    let read = ask(&mut cockpit, false);
    cockpit.on_event(press(KeyCode::F(9))).unwrap();
    cockpit.pump_voice().unwrap();
    assert!(cockpit.editor.is_blank() && read.try_recv().is_err());
    cockpit.on_event(Event::Paste("typed".into())).unwrap();
    cockpit.on_event(press(KeyCode::Enter)).unwrap();
    assert!(matches!(read.try_recv(), Ok(Ok(ReadOutcome::Line(text))) if text == "typed"));

    let read = ask(&mut cockpit, true);
    cockpit.on_event(press(KeyCode::F(10))).unwrap();
    cockpit.on_event(press(KeyCode::F(9))).unwrap();
    cockpit.pump_voice().unwrap();
    assert!(matches!(read.try_recv(), Ok(Ok(ReadOutcome::Line(text))) if text == "review this"));
    assert!(cockpit.editor.is_blank());
    cockpit
        .handle_request(SurfaceRequest::TurnStarted {
            cancel: Arc::new(AtomicBool::new(false)),
        })
        .unwrap();
    cockpit.pump_voice().unwrap();
    assert_eq!(state(&cockpit).phase, VoicePhase::Waiting);
    cockpit.handle_request(SurfaceRequest::TurnEnded).unwrap();
    cockpit
        .handle_request(SurfaceRequest::SpokenReply(
            Reply::from_final("Finished.", false).unwrap(),
        ))
        .unwrap();
    assert_eq!(state(&cockpit).phase, VoicePhase::Speaking);
    let read = ask(&mut cockpit, true);
    cockpit.pump_voice().unwrap();
    assert_eq!(state(&cockpit).phase, VoicePhase::Waiting);
    cockpit.on_event(press(KeyCode::F(9))).unwrap();
    cockpit.on_event(press(KeyCode::F(8))).unwrap();
    cockpit.on_event(press(KeyCode::Char('x'))).unwrap();
    cockpit.pump_voice().unwrap();
    assert_eq!(cockpit.editor.draft(), "x");
    assert!(!state(&cockpit).hands_free);
    assert!(read.try_recv().is_err());
    cockpit.on_event(press(KeyCode::Enter)).unwrap();
    let read = ask(&mut cockpit, true);
    cockpit.on_event(press(KeyCode::F(9))).unwrap();
    cockpit.pump_voice().unwrap();
    assert!(read.try_recv().is_ok());
    assert!(state(&cockpit).replies && state(&cockpit).hands_free);
    let (reply, next) = std::sync::mpsc::sync_channel(1);
    cockpit
        .handle_request(SurfaceRequest::ReadChat {
            prompt: String::new(),
            reply,
            conversation: "second".into(),
        })
        .unwrap();
    cockpit.pump_voice().unwrap();
    assert_eq!(state(&cockpit), newt_core::speech::Model::default());
    assert!(next.try_recv().is_err());

    // Losing focus retires a completed but undelivered transcript. Neither
    // a shortcut nor a reply may start media in the background.
    cockpit.on_event(press(KeyCode::F(10))).unwrap();
    cockpit.on_event(press(KeyCode::F(9))).unwrap();
    cockpit.on_event(Event::FocusLost).unwrap();
    cockpit.on_event(press(KeyCode::F(9))).unwrap();
    cockpit.pump_voice().unwrap();
    assert!(next.try_recv().is_err() && !state(&cockpit).hands_free);
    cockpit.speak_reply(Reply::from_final("Finished.", false).unwrap());
    assert_eq!(state(&cockpit).phase, VoicePhase::Idle);
    cockpit.on_event(Event::FocusGained).unwrap();
    cockpit.pump_voice().unwrap();
    assert_eq!(state(&cockpit).phase, VoicePhase::Idle);
    cockpit.on_event(press(KeyCode::F(8))).unwrap();
    assert_eq!(state(&cockpit).phase, VoicePhase::Listening);
    let mut modes = Vec::new();
    write_mode_restores(&mut modes).unwrap();
    assert!(String::from_utf8_lossy(&modes).contains("?1004l"));
}
