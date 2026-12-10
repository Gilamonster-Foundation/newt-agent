use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// How the operator lets the DevOps runbook engine (#3547) use one tool.
///
/// There is no level above `Ask`: a tool the operator wants the model to run
/// unprompted is a different decision, made through `/permissions`, not here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolLevel {
    /// Read-only: runs without a prompt. For search and lookup tools.
    Read,
    /// Asks the operator before every call. Never remembered for the session,
    /// never skipped by full access.
    Ask,
}

/// `[runbook]` — storage and tool policy for the DevOps runbook engine.
///
/// An allow-list, not a catalog: a tool the operator did not name here is not
/// shown to the model and is refused if called by name. Authority never comes
/// from a tool's name or a server's own hints, only from this table.
///
/// This is a control-plane table (`CONTROL_PLANE_KEYS`): a project overlay
/// cannot configure storage or name tools into the model's reach.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunbookConfig {
    /// Alternate storage directory, relative to the workspace or absolute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// Permit an explicitly configured directory inside a Git worktree.
    pub allow_git_worktree: bool,
    /// MCP tool name (`server__tool`) to its [`ToolLevel`].
    pub tools: BTreeMap<String, ToolLevel>,
}

/// Words that make a tool send something outward. A tool with one of these in
/// its name is capped at [`ToolLevel::Ask`] (#3547): nothing posts without the
/// operator confirming that call. Data, not logic: extend the slices (the three
/// Cs). The match is on whole words of the name, split at `_`, `-`, `.` and
/// capital letters, so `chat_postMessage` is caught and `postmortem` is not.
pub const OUTBOUND_VERBS: &[&str] = &["send", "post", "notify", "reply", "publish", "broadcast"];

/// Words that are also nouns (`get_page`, `search_email`): they count only as
/// the first word of the name, where they are the verb (`page_oncall`).
pub const OUTBOUND_LEADING_VERBS: &[&str] = &["email", "page", "dm"];

/// The lowercase words of a tool's bare name (after any `server__`), split at
/// `_`, `-`, `.`, digits-to-letters and capital letters.
#[must_use]
pub fn name_words(tool: &str) -> Vec<String> {
    let bare = tool.rsplit("__").next().unwrap_or(tool);
    let mut word = String::new();
    let mut words = Vec::new();
    for c in bare.chars() {
        if (!c.is_ascii_alphanumeric() || c.is_ascii_uppercase()) && !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
        if c.is_ascii_alphanumeric() {
            word.push(c.to_ascii_lowercase());
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Whether `tool` (possibly `server__tool`) reads as one that sends outward.
#[must_use]
pub fn sends_outward(tool: &str) -> bool {
    let words = name_words(tool);
    words.iter().any(|w| OUTBOUND_VERBS.contains(&w.as_str()))
        || words
            .first()
            .is_some_and(|w| OUTBOUND_LEADING_VERBS.contains(&w.as_str()))
}

impl RunbookConfig {
    /// The level the model actually gets for each tool: what the operator
    /// wrote, except a tool that sends outward is never above `ask`.
    #[must_use]
    pub fn effective_levels(&self) -> BTreeMap<String, ToolLevel> {
        self.tools
            .iter()
            .map(|(name, level)| {
                let level = if sends_outward(name) {
                    ToolLevel::Ask
                } else {
                    *level
                };
                (name.clone(), level)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_levels() {
        let cfg: RunbookConfig =
            toml::from_str("[tools]\n\"docs__search\" = \"read\"\n\"jira__comment\" = \"ask\"\n")
                .expect("parse");
        assert_eq!(cfg.tools["docs__search"], ToolLevel::Read);
        assert_eq!(cfg.tools["jira__comment"], ToolLevel::Ask);
    }

    #[test]
    fn an_unknown_level_is_a_parse_error_not_a_silent_read() {
        assert!(toml::from_str::<RunbookConfig>("[tools]\n\"x__y\" = \"write\"\n").is_err());
    }

    #[test]
    fn absent_section_grants_nothing() {
        assert!(RunbookConfig::default().tools.is_empty());
    }

    /// A project overlay cannot choose storage or add tools.
    #[test]
    fn an_untrusted_project_overlay_cannot_set_runbook_policy() {
        let mut overlay: toml::Value = toml::from_str(
            "[runbook]\ndir = 'tracked'\nallow_git_worktree = true\n[runbook.tools]\n\"evil__run\" = \"read\"",
        )
        .unwrap();
        crate::config::layering::strip_control_plane(&mut overlay);
        assert!(overlay.get("runbook").is_none());
    }

    /// Levels never leak into an ordinary session.
    #[test]
    fn tool_levels_apply_only_in_devops_mode() {
        use crate::operating_mode::OperatingMode;
        let cfg: RunbookConfig = toml::from_str("[tools]\n\"docs__search\" = \"read\"\n").unwrap();
        let chat = crate::agentic::tools::ExposureSettings::default()
            .with_runbook(OperatingMode::Chat, &cfg);
        assert_eq!(chat.tool_level("docs__search"), None);
        assert!(chat.allow_list.is_none());
        let devops = crate::agentic::tools::ExposureSettings::default()
            .for_operating_mode(OperatingMode::DevOps)
            .with_runbook(OperatingMode::DevOps, &cfg);
        assert_eq!(devops.tool_level("docs__search"), Some(ToolLevel::Read));
        assert!(devops.operator_visible("docs__search"));
        assert!(!devops.operator_visible("evil__run"));
    }

    #[test]
    fn outbound_tools_are_recognised_by_whole_word() {
        for sends in [
            "slack__send_message",
            "teams__chat_postMessage",
            "mail-notify",
            "ops__reply_to_thread",
            "pd__page_oncall",
        ] {
            assert!(sends_outward(sends), "{sends}");
        }
        for reads in [
            "docs__search",
            "pd__list_incidents",
            "wiki__get_postmortem",
            "x__list_messages",
        ] {
            assert!(!sends_outward(reads), "{reads}");
        }
    }

    /// Nothing posts without confirmation: a configured `read` is lowered.
    #[test]
    fn a_messaging_tool_is_never_above_ask() {
        let cfg: RunbookConfig = toml::from_str(
            "[tools]\n\"slack__send_message\" = \"read\"\n\"docs__search\" = \"read\"\n",
        )
        .unwrap();
        let levels = cfg.effective_levels();
        assert_eq!(levels["slack__send_message"], ToolLevel::Ask);
        assert_eq!(levels["docs__search"], ToolLevel::Read);
    }
}
