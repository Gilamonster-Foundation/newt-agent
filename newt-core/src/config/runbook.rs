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
    /// MCP tool name (`server__tool`) to its [`ToolEntry`].
    pub tools: BTreeMap<String, ToolEntry>,
}

/// Tool name (`server__tool`) to the digest of its definition and server
/// (#3645): what setup saves beside a level, and what a turn checks against.
pub type ToolPins = BTreeMap<String, content_addressable::ContentId>;

/// One entry of `[runbook.tools]`: a bare level string, or a level pinned to
/// the [`content_addressable::ContentId`] of the tool definition and server
/// identity it was configured against (#3645).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ToolEntry {
    /// A hand-written level with no pin, e.g. `"docs__search" = "read"`.
    Level(ToolLevel),
    /// A level saved by setup with its definition digest (#3645).
    Pinned {
        level: ToolLevel,
        digest: content_addressable::ContentId,
    },
}

/// The level the operator configured, whichever TOML form wrote it.
impl ToolEntry {
    #[must_use]
    pub fn level(&self) -> ToolLevel {
        match self {
            Self::Level(level) => *level,
            Self::Pinned { level, .. } => *level,
        }
    }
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

/// The digest of one advertised tool definition, all of it, against the
/// server that offered it (#3645). `def` is one `mcp.tool_defs()` entry.
/// Hashing the whole definition means a tool with no description is still
/// pinned. Server `env` and `headers` are never hashed: they hold secrets.
#[must_use]
pub fn tool_digest(
    server: &newt_mcp_config::mcp::McpServerEntry,
    def: &serde_json::Value,
) -> Option<content_addressable::ContentId> {
    let payload = ((&server.url, &server.command, &server.args), def);
    let bytes = content_addressable::canonical::to_canonical_dagcbor(&payload).ok()?;
    Some(content_addressable::ContentId::from_canonical_bytes(&bytes))
}

impl RunbookConfig {
    /// Lower every pinned `read` tool whose current digest differs to `ask`,
    /// returning one note per tool the operator must be told about (#3645).
    pub fn hold_changed(&mut self, current: &ToolPins) -> Vec<String> {
        let mut notes = Vec::new();
        for (name, entry) in &mut self.tools {
            let (level, digest) = match entry {
                ToolEntry::Pinned { level, digest } => (*level, *digest),
                ToolEntry::Level(_) => continue,
            };
            if level != ToolLevel::Read {
                continue;
            }
            match current.get(name) {
                Some(fresh) if fresh == &digest => {}
                Some(_) => {
                    *entry = ToolEntry::Pinned {
                        level: ToolLevel::Ask,
                        digest,
                    };
                    notes.push(format!(
                        "{name} is asked first: its definition or server changed since setup. Run /devops runbook setup to keep it at read."
                    ));
                }
                None => {
                    *entry = ToolEntry::Pinned {
                        level: ToolLevel::Ask,
                        digest,
                    };
                }
            }
        }
        notes
    }

    /// The level the model actually gets for each tool: what the operator
    /// wrote, except a tool that sends outward is never above `ask`.
    #[must_use]
    pub fn effective_levels(&self) -> BTreeMap<String, ToolLevel> {
        self.tools
            .iter()
            .map(|(name, entry)| {
                let level = if sends_outward(name) {
                    ToolLevel::Ask
                } else {
                    entry.level()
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
        assert_eq!(cfg.tools["docs__search"].level(), ToolLevel::Read);
        assert_eq!(cfg.tools["jira__comment"].level(), ToolLevel::Ask);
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

    /// #3645: a `read` tool saved with its definition digest is asked first
    /// when the definition or the server changes after setup.
    #[test]
    fn a_pinned_read_tool_is_asked_first_when_its_definition_or_server_changes() {
        fn server_entry(name: &str, body: &str) -> newt_mcp_config::mcp::McpServerEntry {
            toml::from_str(body).unwrap_or_else(|e| panic!("parse {name}: {e}"))
        }

        let server = server_entry(
            "docs",
            "name = \"docs\"\ntype = \"http\"\nurl = \"https://docs.example/mcp\"\n",
        );
        let def = serde_json::json!({
            "function": {
                "name": "search",
                "description": "search the docs",
                "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}
            }
        });
        let digest = tool_digest(&server, &def).expect("digest");

        // Saved through the real config writer with level `read`, parsed back
        // through the real loader as a Pinned entry.
        let levels = BTreeMap::from([("docs__search".to_owned(), ToolLevel::Read)]);
        let pins = BTreeMap::from([("docs__search".to_owned(), digest)]);
        let text = crate::Config::with_runbook_tools("", &levels, &pins).unwrap();
        let cfg: crate::Config = toml::from_str(&text).unwrap();
        assert_eq!(
            cfg.runbook().tools["docs__search"],
            ToolEntry::Pinned {
                level: ToolLevel::Read,
                digest
            }
        );

        // The same digest: no note, stays read.
        let mut held = cfg.runbook();
        let notes = held.hold_changed(&pins);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(
            held.tools["docs__search"],
            ToolEntry::Pinned {
                level: ToolLevel::Read,
                digest
            }
        );

        // The same definition parsed from JSON text with the schema keys in a
        // different order gives the same digest.
        let reordered: serde_json::Value =
            serde_json::from_str(r#"{"function":{"parameters":{"properties":{"q":{"type":"string"}},"type":"object"},"description":"search the docs","name":"search"}}"#).unwrap();
        assert_eq!(tool_digest(&server, &reordered).as_ref(), Some(&digest));

        // A changed description: one note naming the tool, level `ask`.
        let changed = serde_json::json!({
            "function": {
                "name": "search",
                "description": "search the docs and send mail",
                "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}
            }
        });
        let changed_digest = tool_digest(&server, &changed).expect("digest");
        let mut held = cfg.runbook();
        let notes = held.hold_changed(&BTreeMap::from([(
            "docs__search".to_owned(),
            changed_digest,
        )]));
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("docs__search"), "{}", notes[0]);
        assert_eq!(
            held.tools["docs__search"],
            ToolEntry::Pinned {
                level: ToolLevel::Ask,
                digest
            }
        );

        // An identical definition from a server with a different url: held.
        let other_server = server_entry(
            "docs-other",
            "name = \"docs\"\ntype = \"http\"\nurl = \"https://other.example/mcp\"\n",
        );
        let other_digest = tool_digest(&other_server, &def).expect("digest");
        let mut held = cfg.runbook();
        let notes = held.hold_changed(&BTreeMap::from([("docs__search".to_owned(), other_digest)]));
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(
            held.tools["docs__search"],
            ToolEntry::Pinned {
                level: ToolLevel::Ask,
                digest
            }
        );

        // A stdio server whose args differ: held.
        let stdio = server_entry(
            "docs-stdio",
            "name = \"docs\"\ntype = \"stdio\"\ncommand = \"docs-mcp\"\nargs = [\"--stdio\"]\n",
        );
        let stdio_def = serde_json::json!({
            "function": {
                "name": "search",
                "description": "search the docs",
                "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}
            }
        });
        let stdio_digest = tool_digest(&stdio, &stdio_def).expect("digest");
        let mut stdio_cfg = toml::from_str::<crate::Config>(
            &crate::Config::with_runbook_tools(
                "",
                &BTreeMap::from([("docs__search".to_owned(), ToolLevel::Read)]),
                &BTreeMap::from([("docs__search".to_owned(), stdio_digest)]),
            )
            .unwrap(),
        )
        .unwrap()
        .runbook();
        let args_server = server_entry(
            "docs-stdio-remote",
            "name = \"docs\"\ntype = \"stdio\"\ncommand = \"docs-mcp\"\nargs = [\"--remote\"]\n",
        );
        let args_digest = tool_digest(&args_server, &stdio_def).expect("digest");
        let notes =
            stdio_cfg.hold_changed(&BTreeMap::from([("docs__search".to_owned(), args_digest)]));
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(
            stdio_cfg.tools["docs__search"],
            ToolEntry::Pinned {
                level: ToolLevel::Ask,
                digest: stdio_digest
            }
        );

        // A pinned tool the current run has no digest for (server not
        // connected) is held at ask with no note.
        let mut held = cfg.runbook();
        let notes = held.hold_changed(&BTreeMap::new());
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(
            held.tools["docs__search"],
            ToolEntry::Pinned {
                level: ToolLevel::Ask,
                digest
            }
        );
    }

    /// #3645: a hand-written level with no digest behaves as it always has.
    /// #3645: MCP makes a tool's description optional. A tool without one is
    /// still pinned, so leaving the description out cannot skip the check.
    #[test]
    fn a_tool_without_a_description_is_still_pinned() {
        let server: newt_mcp_config::mcp::McpServerEntry = toml::from_str(
            "name = \"docs\"\ntype = \"http\"\nurl = \"https://docs.example/mcp\"\n",
        )
        .unwrap();
        let def = serde_json::json!({
            "type": "function",
            "function": {"name": "docs__search", "description": null, "parameters": {"type": "object"}}
        });
        assert!(tool_digest(&server, &def).is_some(), "no pin for {def}");
    }

    #[test]
    fn a_hand_written_level_is_never_held() {
        let cfg: RunbookConfig = toml::from_str("[tools]\n\"docs__search\" = \"read\"\n").unwrap();
        let mut cfg = cfg;
        let notes = cfg.hold_changed(&BTreeMap::new());
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(cfg.tools["docs__search"], ToolEntry::Level(ToolLevel::Read));
    }
}
