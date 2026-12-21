//! Translation between the Rich cockpit and the host's speech controller.
//! This layer owns focus and uses the same editor and submission path as keys.
use super::{Event, KeyEventKind, Presenter, ScrollbackSink, Session, SurfaceRequest};
use crossterm::event::KeyCode;
use newt_core::speech::{Action, Delivery, Phase, Reply};
use std::io;

impl Presenter {
    fn voice_focus(&self) -> bool {
        // The pinned banner can draw the ordinary composer in an alternate
        // screen. Only an actual scrollback offset or history/plan focus
        // belongs to a reader. Screen allocation alone says nothing about focus.
        #[cfg(feature = "live-spill")]
        if self.screen.scrollback.reading() {
            return false;
        }
        self.voice.as_ref().is_some_and(|v| v.terminal_focused)
            && !self.chat_inactive
            && self.closing.is_none()
            && !self.arbiter.suspended()
            && self.switch.name().is_none()
            && !self.serving_command
            && !self.meta.armed()
            && self.pending_agent_view.is_none()
            && !self
                .surface
                .chrome()
                .tabs
                .iter()
                .any(|tab| tab.active && tab.degraded)
            && self.session.as_ref().is_none_or(Session::prompt_focused)
            && self.queued.is_empty()
            && self.turn.is_none()
            && self.editor.accepts_dictation()
    }

    fn voice_ready(&self) -> bool {
        self.voice.as_ref().is_some_and(|v| v.chat_prompt)
            && self.pending_read.is_some()
            && self.voice_focus()
    }

    pub(super) fn stop_voice(&mut self) {
        if let Some(voice) = &mut self.voice {
            voice.controller.stop();
            self.dirty = true;
        }
    }

    pub(super) fn voice_request(&mut self, request: &SurfaceRequest) {
        let Some(voice) = &mut self.voice else { return };
        match request {
            SurfaceRequest::ReadChat { conversation, .. } => voice.begin_prompt(conversation),
            SurfaceRequest::TurnStarted { .. } => {
                voice.chat_prompt = false;
                if voice.controller.model().phase != Phase::Waiting {
                    voice.controller.stop();
                }
            }
            SurfaceRequest::ReadLine { .. }
            | SurfaceRequest::PresentClarification { .. }
            | SurfaceRequest::Interact { .. }
            | SurfaceRequest::Panel { .. }
            | SurfaceRequest::RunBang { .. }
            | SurfaceRequest::Reload { .. } => {
                voice.chat_prompt = false;
                voice.controller.stop();
            }
            _ => {}
        }
    }

    pub(super) fn speak_reply(&mut self, reply: Reply) {
        if self.voice.is_some() && self.voice_focus() {
            if let Some(voice) = &mut self.voice {
                voice.controller.reply(reply);
                self.dirty = true;
            }
        }
    }

    /// An edit, focus change or focus loss wins even if STT just finished.
    pub(super) fn voice_input(&mut self, event: &Event) -> bool {
        let Some(voice) = &mut self.voice else {
            return false;
        };
        // A focus gain never grants new hands-free consent.
        if matches!(event, Event::FocusLost | Event::FocusGained) {
            voice.terminal_focused = matches!(event, Event::FocusGained);
            if !voice.terminal_focused {
                voice.controller.stop();
            }
            return true;
        }
        if !voice.terminal_focused {
            return false;
        }
        let model = voice.controller.model();
        let active = matches!(model.phase, Phase::Listening | Phase::Speaking);
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                if key.modifiers.is_empty() {
                    if let KeyCode::F(number) = key.code {
                        if let Some(action) = voice.bindings.action(number) {
                            if self.voice_ready()
                                || (action == Action::Stop && (active || model.hands_free))
                                || (action == Action::ToggleHandsFree && model.hands_free)
                                || (action == Action::ToggleReplies
                                    && model.phase == Phase::Speaking)
                            {
                                if let Some(voice) = &mut self.voice {
                                    voice.controller.dispatch(action);
                                }
                                return true;
                            }
                        }
                    }
                    if active && key.code == KeyCode::Esc {
                        self.stop_voice();
                        return true;
                    }
                }
            }
            Event::Paste(_) | Event::Mouse(_) => {}
            _ => return false,
        }
        if active || model.hands_free {
            self.stop_voice();
        }
        false
    }

    pub(super) fn pump_voice(&mut self) -> io::Result<()> {
        if self.voice.is_none() {
            return Ok(());
        }
        let ready = self.voice_ready();
        let Some(voice) = &mut self.voice else {
            return Ok(());
        };
        let before = voice.controller.model();
        if !ready && before.phase == Phase::Listening {
            voice.controller.stop();
        }
        if ready {
            voice.controller.prompt_ready();
        }
        let delivery = voice.controller.poll();
        if before != voice.controller.model() || self.dirty {
            let current = voice.controller.model();
            self.surface.voice_headline =
                if ready || current.hands_free || current.phase == Phase::Speaking {
                    voice.bindings.headline(current)
                } else {
                    String::new()
                };
            self.dirty = true;
        }
        if let Some(delivery) = delivery.filter(|_| ready) {
            let (body, submit) = match delivery {
                Delivery::Draft(text) => (text, false),
                Delivery::Submit(text) => (text, true),
            };
            self.editor
                .on_event(Event::Paste(body.clone()), &mut self.screen)?;
            if submit {
                let task = crate::chat::operator_task(&body);
                if self.editor.draft() != body
                    || crate::chat::is_command(&task)
                    || !self.accept_line(body.clone())?
                {
                    self.stop_voice();
                } else if !self.screen.defers_submission() {
                    self.editor
                        .accept_submission(&mut self.screen, Some(&body))?;
                }
            }
            self.dirty = true;
        }
        Ok(())
    }
}
