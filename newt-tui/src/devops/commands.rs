//! Local slash commands select the operator pane; the model cannot call them.
use super::{DevOps, HELP};
use anyhow::{bail, ensure, Context, Result};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Command<'a> {
    On(&'a str),
    Watch(u64),
    Drive,
    Off,
    Status,
    Configure(&'static str),
}

impl<'a> Command<'a> {
    pub(crate) fn parse(input: &'a str) -> Result<Self> {
        let arg = input.trim();
        let (verb, rest) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
        let rest = rest.trim();
        let words: Vec<_> = rest.split_whitespace().collect();
        Ok(match (verb, words.as_slice()) {
            ("on", [] | ["vertical" | "horizontal"] | ["attach", _]) => Self::On(rest),
            ("drive", []) => Self::Drive,
            ("off", []) => Self::Off,
            ("" | "status", []) => Self::Status,
            ("watch", ["off"]) => Self::Configure("watch off"),
            ("watch", [] | ["on"]) => Self::Watch(10),
            ("watch", [seconds] | ["on", seconds]) => {
                let interval = "Choose a watch interval from 2 to 300 seconds.";
                let seconds = seconds.parse().context(interval)?;
                ensure!((2..=300).contains(&seconds), "{interval}");
                Self::Watch(seconds)
            }
            ("pause", []) => Self::Configure("pause"),
            ("resume", []) => Self::Configure("resume"),
            ("revoke", []) => Self::Configure("revoke"),
            ("pi", ["on"]) => Self::Configure("pi on"),
            ("pi", ["off"]) => Self::Configure("pi off"),
            _ => bail!("{HELP}"),
        })
    }

    /// A bounded action label for the journal. Pane IDs and shell text are private.
    pub(crate) fn operation(self) -> Option<&'static str> {
        match self {
            Self::Status => None,
            Self::On(_) => Some("on"),
            Self::Off => Some("off"),
            Self::Watch(_) => Some("watch"),
            Self::Drive => Some("drive"),
            Self::Configure(action) => Some(action),
        }
    }

    pub(crate) fn apply(
        self,
        current: &mut Option<DevOps>,
        interactive: bool,
        cwd: &Path,
        conversation: &str,
        watch: impl FnOnce(&mut DevOps, u64) -> Result<String>,
    ) -> Result<String> {
        let layout = match self {
            Self::Status => {
                return Ok(current
                    .as_ref()
                    .map_or_else(|| format!("DevOps off.\n{HELP}"), DevOps::status))
            }
            Self::Off => {
                *current = None;
                return Ok("DevOps off.".into());
            }
            Self::Configure(arg) => {
                return current
                    .as_mut()
                    .context("DevOps is off. Use /devops on, watch, or drive.")?
                    .configure(arg)
            }
            Self::On(layout) => layout,
            Self::Watch(_) | Self::Drive => "",
        };
        let panes = DevOps::select(current, layout, interactive, cwd, conversation)?;
        if let Self::Watch(seconds) = self {
            return watch(panes, seconds);
        }
        let driving = self == Self::Drive;
        if panes.driving != driving {
            panes.typing = false;
        }
        panes.driving = driving;
        panes.paused = false;
        Ok(panes.status())
    }
}
