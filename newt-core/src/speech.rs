//! Session-local speech policy. Frontends supply actions and render snapshots.

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Nonblocking port. Each instance belongs to one conversation. Interrupt
/// retires even a finished result that the host has not collected yet.
pub trait Plugin: Send {
    fn listen(&mut self) -> Result<()>;
    fn speak(&mut self, text: &str) -> Result<()>;
    fn interrupt(&mut self);
    fn poll(&mut self) -> Option<Result<Event>>;
}

/// Only final utterances cross the port.
pub enum Event {
    Transcript(String),
    PlaybackFinished,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Dictate,
    ToggleHandsFree,
    ToggleReplies,
    Stop,
}

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Listening,
    Waiting,
    Speaking,
    Failed,
}

/// Safe to render in a terminal, window or status tray. No transcript or audio.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Model {
    pub phase: Phase,
    pub hands_free: bool,
    pub replies: bool,
}

/// The host must recheck focus and route submissions through its normal intake.
#[derive(PartialEq, Eq)]
pub enum Delivery {
    Draft(String),
    Submit(String),
}

/// Only constructed from the permitted, completed assistant answer. Suppress
/// ambiguous channels, markup, control sequences and code blocks as a whole.
pub struct Reply(String);

impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Reply([redacted])")
    }
}

impl Reply {
    /// A plain chat may omit metrics. A turn that reports an abnormal
    /// stopping condition never authorizes playback of its diagnostics.
    pub fn from_turn(
        text: &str,
        leading_reasoning: bool,
        reason: Option<crate::TurnEndReason>,
    ) -> Option<Self> {
        use crate::TurnEndReason::{AwaitingOperator, Completed};
        match reason {
            None | Some(Completed | AwaitingOperator) => Self::from_final(text, leading_reasoning),
            _ => None,
        }
    }

    pub fn from_final(text: &str, leading_reasoning: bool) -> Option<Self> {
        if leading_reasoning
            || text.trim().is_empty()
            || text.len() > 8192
            || text.trim_start().starts_with(['{', '['])
            || text.contains(['<', '>'])
            || text.contains("```")
            || text.contains("~~~")
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return None;
        }
        Some(Self(text.trim().to_owned()))
    }
}

/// One controller per host session. The frontend owns the editor and the
/// harness owns history, permissions, tool calls and the turn lifecycle.
pub struct Voice {
    plugin: Box<dyn Plugin>,
    model: Model,
}

impl Voice {
    pub fn new(plugin: Box<dyn Plugin>) -> Self {
        Self {
            plugin,
            model: Model::default(),
        }
    }

    pub fn model(&self) -> Model {
        self.model
    }

    /// Call only at a blank, enabled prompt for actions that begin capture.
    pub fn dispatch(&mut self, action: Action) {
        match action {
            Action::Dictate if self.model.phase == Phase::Listening => self.stop(),
            Action::Dictate => self.listen(false),
            Action::ToggleHandsFree if self.model.hands_free => self.stop(),
            Action::ToggleHandsFree => self.listen(true),
            Action::ToggleReplies => {
                self.model.replies = !self.model.replies;
                if !self.model.replies && self.model.phase == Phase::Speaking {
                    self.stop();
                }
            }
            Action::Stop => self.stop(),
        }
    }

    /// Re-arm only when the host explicitly offers a fresh prompt.
    pub fn prompt_ready(&mut self) {
        if self.model.hands_free && self.model.phase == Phase::Waiting {
            self.listen(true);
        }
    }

    pub fn reply(&mut self, reply: Reply) {
        if self.model.replies && matches!(self.model.phase, Phase::Idle | Phase::Waiting) {
            if self.plugin.speak(&reply.0).is_ok() {
                self.model.phase = Phase::Speaking;
            } else {
                self.fail();
            }
        }
    }

    fn listen(&mut self, hands_free: bool) {
        if self.model.phase == Phase::Speaking || self.model.phase == Phase::Listening {
            self.plugin.interrupt();
        }
        if self.plugin.listen().is_ok() {
            self.model.phase = Phase::Listening;
            self.model.hands_free = hands_free;
        } else {
            self.fail();
        }
    }

    pub fn stop(&mut self) {
        self.plugin.interrupt();
        self.model.hands_free = false;
        self.model.phase = Phase::Idle;
    }

    fn fail(&mut self) {
        self.stop();
        self.model.phase = Phase::Failed;
    }

    /// Poll from any event loop. Silence or an error disables automatic
    /// capture. An ambiguous transcript always requires an explicit review.
    pub fn poll(&mut self) -> Option<Delivery> {
        if !matches!(self.model.phase, Phase::Listening | Phase::Speaking) {
            return None;
        }
        match (self.model.phase, self.plugin.poll()?) {
            (Phase::Speaking, Ok(Event::PlaybackFinished)) => {
                self.model.phase = if self.model.hands_free {
                    Phase::Waiting
                } else {
                    Phase::Idle
                };
                None
            }
            (Phase::Listening, Ok(Event::Transcript(text))) => {
                if text.len() > 8192
                    || text
                        .chars()
                        .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
                {
                    self.fail();
                    return None;
                }
                let prompt = text.trim();
                if prompt.is_empty() {
                    self.stop();
                    return None;
                }
                // Commands and shell escapes belong to the human editor.
                if self.model.hands_free
                    && !text.contains(['\r', '\n', '\t'])
                    && !prompt.starts_with(['/', '!', ':'])
                    && !["exit", "quit"]
                        .iter()
                        .any(|v| v.eq_ignore_ascii_case(prompt))
                {
                    self.model.phase = Phase::Waiting;
                    return Some(Delivery::Submit(prompt.to_owned()));
                }
                self.stop();
                Some(Delivery::Draft(prompt.to_owned()))
            }
            _ => {
                self.fail();
                None
            }
        }
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.plugin.interrupt();
    }
}
#[cfg(test)]
mod tests;
