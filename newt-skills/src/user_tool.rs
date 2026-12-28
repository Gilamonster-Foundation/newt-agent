//! Parse a tool declaration without loading any code from the tool directory.

use crate::{split_frontmatter, validate_skill_name, Result, SkillError, SkillScope};
use serde::{Deserialize, Deserializer};
use std::fs;
use std::io::Read;
use std::path::Path;

/// Maximum size of one UTF-8 manifest or runner.
pub const TOOL_FILE_LIMIT: usize = 64 * 1024;

/// The operator's declaration. The executing host checks parameter semantics
/// and meets the declared resources with the live session before each call.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserTool {
    pub name: String,
    pub description: String,
    pub parameters: serde_yaml::Value,
    pub caveats: ToolCaveats,
}

/// Unlike a SKILL.md hint, an omitted tool capability grants nothing.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCaveats {
    #[serde(deserialize_with = "scope")]
    pub exec: SkillScope,
    #[serde(default = "empty", deserialize_with = "scope")]
    pub fs_read: SkillScope,
    #[serde(default = "empty", deserialize_with = "scope")]
    pub fs_write: SkillScope,
    #[serde(default = "empty", deserialize_with = "scope")]
    pub net: SkillScope,
}

fn empty() -> SkillScope {
    SkillScope::Only(Default::default())
}

fn scope<'de, D: Deserializer<'de>>(de: D) -> std::result::Result<SkillScope, D::Error> {
    use serde::de::Error;
    let value = serde_yaml::Value::deserialize(de)?;
    if value.as_str() == Some("none") {
        return Ok(empty());
    }
    if !value.as_mapping().is_some_and(|map| map.len() == 1) {
        return Err(D::Error::custom("use none or an explicit only list"));
    }
    serde_yaml::from_value(value).map_err(D::Error::custom)
}

impl UserTool {
    /// Check a declaration name before the tool exists. Leave room for
    /// the host's user_ prefix and keep MCP names separate.
    ///
    /// # Errors
    /// Reject invalid skill names and names outside the tool grammar.
    pub fn validate_name(name: &str) -> Result<()> {
        validate_skill_name(name)?;
        if name.len() > 59
            || name.contains('.')
            || name.contains("__")
            || !name.as_bytes()[0].is_ascii_alphabetic()
        {
            return Err(SkillError::Unsupported("invalid tool declaration"));
        }
        Ok(())
    }

    /// Parse TOOL.md frontmatter.
    ///
    /// # Errors
    /// Reject unknown fields, unrestricted grants and invalid declarations.
    pub fn parse(document: &str) -> Result<Self> {
        if document.len() > TOOL_FILE_LIMIT {
            return Err(SkillError::Unsupported("tool declaration is too large"));
        }
        let (yaml, _) = split_frontmatter(document)?;
        let tool: Self = serde_yaml::from_str(yaml)?;
        Self::validate_name(&tool.name)?;
        if tool.description.trim().is_empty()
            || tool.description.len() > 1024
            || tool.description.chars().any(char::is_control)
            || !tool.parameters.is_mapping()
        {
            return Err(SkillError::Unsupported("invalid tool declaration"));
        }
        Ok(tool)
    }
}

/// The bytes captured at discovery. Hosts must execute the reviewed snapshot.
#[derive(Clone)]
pub struct UserToolSource {
    pub document: String,
    pub entrypoint: String,
    pub runner: String,
}

fn regular_text(path: &Path) -> Option<String> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > TOOL_FILE_LIMIT as u64 {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata().ok()?;
        if opened.nlink() != 1 || (opened.dev(), opened.ino()) != (meta.dev(), meta.ino()) {
            return None;
        }
    }
    let mut bytes = String::new();
    file.take(TOOL_FILE_LIMIT as u64 + 1)
        .read_to_string(&mut bytes)
        .ok()?;
    (bytes.len() <= TOOL_FILE_LIMIT && !bytes.trim().is_empty() && !bytes.contains('\0'))
        .then_some(bytes)
}

fn capture(entry: fs::DirEntry) -> Option<UserToolSource> {
    let folder = entry.file_name().into_string().ok()?;
    validate_skill_name(&folder).ok()?;
    if !entry.file_type().ok()?.is_dir() {
        return None;
    }
    let dir = entry.path();
    let document = regular_text(&dir.join("TOOL.md"))?;
    if UserTool::parse(&document).ok()?.name != folder {
        return None;
    }
    let mut entries = ["run", "run.py", "run.sh"]
        .into_iter()
        .filter(|name| dir.join(name).symlink_metadata().is_ok());
    let entrypoint = entries.next()?;
    if entries.next().is_some() {
        return None;
    }
    let runner = regular_text(&dir.join(entrypoint))?;
    Some(UserToolSource {
        document,
        entrypoint: entrypoint.into(),
        runner,
    })
}

/// Discover only immediate, correctly named folders under an operator root.
/// As with skills, missing, ambiguous and unreadable entries are skipped.
#[must_use]
pub fn discover_user_tools(root: &Path) -> Vec<UserToolSource> {
    if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    entries.into_iter().filter_map(capture).take(64).collect()
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:40 EST | Date: 2026-12-27
