//! `[tui] shepherd` — who implements an approved plan (#3370).
//!
//! The vocabulary and its resolution live with the rest of the config, so the
//! settings form, the session loop and a headless caller read one answer.

use serde::{Deserialize, Serialize};

use super::Config;

/// The session override `/settings shepherd` writes.
pub const SHEPHERD_ENV: &str = "NEWT_SHEPHERD";

/// The `shepherd` session setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShepherdSetting {
    /// The context that wrote the plan implements it.
    Off,
    /// Plan approval offers shepherding as a choice. The default: it adds one
    /// answer to a question the operator is already asked, and only for a
    /// plan of more than one step, so nobody has to know the setting exists
    /// to be offered members. A blank answer still means the plain yes.
    #[default]
    Ask,
    /// Every approved plan with more than one step is shepherded.
    On,
}

/// What plan approval does with a plan, given the setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtApproval {
    /// Seed the implementation turn, as before shepherd mode existed.
    Implement,
    /// Offer "approve and shepherd" beside "approve".
    Offer,
    /// Shepherd the plan on approval.
    Shepherd,
}

impl ShepherdSetting {
    pub const ALL: [Self; 3] = [Self::Off, Self::Ask, Self::On];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Ask => "ask",
            Self::On => "on",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|s| s.as_str().eq_ignore_ascii_case(text.trim()))
    }

    /// A plan of one step has nothing to hand out, so it is never shepherded.
    #[must_use]
    pub fn at_approval(self, open_steps: usize) -> AtApproval {
        match self {
            Self::On if open_steps > 1 => AtApproval::Shepherd,
            Self::Ask if open_steps > 1 => AtApproval::Offer,
            _ => AtApproval::Implement,
        }
    }
}

impl std::fmt::Display for ShepherdSetting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl ShepherdSetting {
    /// The setting in force: a valid session override, else `[tui] shepherd`,
    /// else off. Pure, so callers and tests never race on the environment.
    #[must_use]
    pub fn resolve(session_override: Option<&str>, cfg: &Config) -> Self {
        session_override
            .and_then(Self::parse)
            .unwrap_or_else(|| cfg.tui.as_ref().map(|t| t.shepherd).unwrap_or_default())
    }
}

/// The shepherd setting this session resolves to, over the live
/// [`SHEPHERD_ENV`] override.
#[must_use]
pub fn shepherd_setting(cfg: &Config) -> ShepherdSetting {
    ShepherdSetting::resolve(std::env::var(SHEPHERD_ENV).ok().as_deref(), cfg)
}
