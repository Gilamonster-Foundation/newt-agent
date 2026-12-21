//! Rich view bindings for the renderer-independent Newt speech controller.
use anyhow::{ensure, Result};
use newt_core::speech::{Action, Model, Phase, Plugin, Voice};
use serde::Deserialize;
use std::sync::OnceLock;

struct Registration {
    factory: fn() -> Box<dyn Plugin>,
    bindings: Bindings,
}

static PLUGIN: OnceLock<Registration> = OnceLock::new();

/// Register an in-process provider for subsequent Rich sessions. The optional
/// NEWT_VOICE_CONTROLS file changes key bindings without touching the policy.
pub fn install(factory: fn() -> Box<dyn Plugin>) -> Result<()> {
    let source = match std::env::var_os("NEWT_VOICE_CONTROLS") {
        Some(path) => std::fs::read_to_string(path)?,
        None => include_str!("../assets/speech.toml").to_owned(),
    };
    let bindings = Bindings::parse(&source)?;
    PLUGIN
        .set(Registration { factory, bindings })
        .map_err(|_| anyhow::anyhow!("speech plugin already installed"))
}

pub(crate) fn installed() -> bool {
    PLUGIN.get().is_some()
}

pub(crate) fn registered() -> Option<MountedVoice> {
    let provider = PLUGIN.get()?;
    Some(MountedVoice {
        chat_prompt: false,
        terminal_focused: true,
        conversation: None,
        factory: provider.factory,
        controller: Voice::new((provider.factory)()),
        bindings: provider.bindings.clone(),
    })
}

pub(crate) struct MountedVoice {
    pub(crate) chat_prompt: bool,
    pub(crate) terminal_focused: bool,
    conversation: Option<String>,
    factory: fn() -> Box<dyn Plugin>,
    pub(crate) controller: Voice,
    pub(crate) bindings: Bindings,
}

impl MountedVoice {
    pub(crate) fn begin_prompt(&mut self, id: &str) {
        // A single presenter can host several tabs. Drop the old provider
        // and both grants before this tab can accept an utterance.
        if self
            .conversation
            .as_deref()
            .is_some_and(|prior| prior != id)
        {
            self.controller = Voice::new((self.factory)());
        }
        if self.conversation.as_deref() != Some(id) {
            self.conversation = Some(id.to_owned());
        }
        self.chat_prompt = true;
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bindings {
    status: Status,
    control: Vec<Control>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    key: u8,
    action: Action,
    label: String,
    active_label: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Status {
    listening: String,
    waiting: String,
    speaking: String,
    failed: String,
}

impl Bindings {
    pub(crate) fn parse(source: &str) -> Result<Self> {
        let view: Self = toml::from_str(source)?;
        let plain =
            |s: &str| !s.trim().is_empty() && s.len() <= 80 && !s.chars().any(char::is_control);
        let s = &view.status;
        for label in [&s.listening, &s.waiting, &s.speaking, &s.failed] {
            ensure!(plain(label), "invalid voice status label");
        }
        for (i, entry) in view.control.iter().enumerate() {
            let n = entry.key;
            ensure!(
                matches!(n, 1..=3 | 5 | 8..=12)
                    && !view.control[..i]
                        .iter()
                        .any(|prior| prior.key == n || prior.action == entry.action),
                "unavailable or duplicate voice binding F{n}"
            );
            let toggle = matches!(
                entry.action,
                Action::ToggleHandsFree | Action::ToggleReplies
            );
            ensure!(
                plain(&entry.label)
                    && entry.active_label.as_deref().is_none_or(plain)
                    && entry.active_label.is_some() == toggle,
                "invalid voice labels for F{n}"
            );
        }
        ensure!(
            view.control
                .iter()
                .any(|entry| entry.action == Action::Dictate),
            "voice controls require a dictate key"
        );
        Ok(view)
    }

    pub(crate) fn action(&self, number: u8) -> Option<Action> {
        self.control
            .iter()
            .find(|entry| entry.key == number)
            .map(|entry| entry.action)
    }

    pub(crate) fn headline(&self, model: Model) -> String {
        self.control
            .iter()
            .map(|entry| {
                let label = match entry.action {
                    Action::Dictate => match model.phase {
                        Phase::Idle => &entry.label,
                        Phase::Listening => &self.status.listening,
                        Phase::Waiting => &self.status.waiting,
                        Phase::Speaking => &self.status.speaking,
                        Phase::Failed => &self.status.failed,
                    },
                    Action::ToggleHandsFree if model.hands_free => {
                        entry.active_label.as_ref().unwrap_or(&entry.label)
                    }
                    Action::ToggleReplies if model.replies => {
                        entry.active_label.as_ref().unwrap_or(&entry.label)
                    }
                    _ => &entry.label,
                };
                format!("F{} {label}", entry.key)
            })
            .collect::<Vec<_>>()
            .join(" | ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_can_omit_automatic_submission_and_relabel_states() {
        let source = include_str!("../assets/speech.toml");
        let custom = source
            .split("[[control]]")
            .take(2)
            .collect::<Vec<_>>()
            .join("[[control]]")
            .replace("listening (stop)", "recording");
        let keys = Bindings::parse(&custom).unwrap();
        assert_eq!(keys.action(9), None);
        assert_eq!(
            keys.headline(Model {
                phase: Phase::Listening,
                ..Model::default()
            }),
            "F8 recording"
        );
        assert!(Bindings::parse(&source.replace("toggle_replies", "toggle_hands_free")).is_err());
        assert!(Bindings::parse(&source.replace("read off", "read\\u001b")).is_err());
    }

    #[test]
    fn document_controls_the_keys_and_their_visible_hints() {
        let source = include_str!("../assets/speech.toml");
        let keys = Bindings::parse(&source.replace("= 8", "= 11")).unwrap();
        assert_eq!(keys.action(11), Some(Action::Dictate));
        assert_eq!(keys.action(8), None);
        assert!(keys.headline(Model::default()).contains("F11 dictate"));
        for bad in [4, 6, 7, 9, 13] {
            assert!(Bindings::parse(&source.replace("= 8", &format!("= {bad}"))).is_err());
        }
    }
}
