//! User-editable, title-keyed guidance prose.
//!
//! Each variant is a Markdown file in the operator's guidance directory.
//! Removing an override restores the built-in prose for that title.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

/// One guidance variant: a title, the prose, and whether it is currently an
/// operator override or the built-in default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuidanceEntry {
    /// The title key the variant is stored under.
    pub title: String,
    /// The prose that steering would inject for this title.
    pub prose: String,
    /// True when this entry came from an operator file; false when it is the
    /// built-in default (no override file exists).
    pub is_override: bool,
}

/// A title-keyed guidance registry rooted at a directory.
///
/// All methods take `&self` and resolve paths from `root`, so tests can inject
/// an in-memory-style root and the real code passes the user config dir.
#[derive(Debug)]
pub struct GuidanceStore {
    root: PathBuf,
    defaults: BTreeMap<String, String>,
}

impl GuidanceStore {
    /// Load only from the user configuration directory.
    pub fn from_user_config() -> Option<Self> {
        let dir = crate::Config::user_config_dir()?.join("guidance");
        Some(Self::new(dir, Self::builtin_defaults()))
    }

    /// A store at an explicit root with an explicit default set. This is the
    /// seam tests use; production uses [`GuidanceStore::from_user_config`].
    pub fn new(root: PathBuf, defaults: BTreeMap<String, String>) -> Self {
        Self { root, defaults }
    }

    /// Publication is the first title consumed by the workflow reminder.
    pub fn builtin_defaults() -> BTreeMap<String, String> {
        BTreeMap::from([(
            "publication".to_owned(),
            crate::agentic::REFACTOR_PUBLISH_GUIDANCE.to_owned(),
        )])
    }

    fn file_for(&self, title: &str) -> io::Result<PathBuf> {
        // Reject ambiguous spellings instead of rewriting them into a
        // different file's name, including on case-insensitive volumes.
        if title.is_empty()
            || !title
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "guidance titles use lowercase ASCII letters, digits, '-' and '_'",
            ));
        }
        Ok(self.root.join(format!("{title}.md")))
    }

    /// Built-in and operator-defined titles, in title order.
    pub fn list(&self) -> Vec<GuidanceEntry> {
        let mut titles: BTreeSet<_> = self.defaults.keys().cloned().collect();
        if let Ok(entries) = std::fs::read_dir(&self.root) {
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|t| t.is_file()) {
                    continue;
                }
                let name = entry.file_name();
                if let Some(title) = name.to_str().and_then(|n| n.strip_suffix(".md")) {
                    if self.file_for(title).is_ok() {
                        titles.insert(title.to_owned());
                    }
                }
            }
        }
        titles.into_iter().map(|title| self.get(&title)).collect()
    }

    /// A missing, unreadable or blank file uses the built-in text.
    pub fn get(&self, title: &str) -> GuidanceEntry {
        let custom = self
            .file_for(title)
            .ok()
            .filter(|file| file.symlink_metadata().is_ok_and(|m| m.is_file()))
            .and_then(|file| std::fs::read_to_string(file).ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        GuidanceEntry {
            title: title.to_owned(),
            is_override: custom.is_some(),
            prose: custom
                .or_else(|| self.defaults.get(title).cloned())
                .unwrap_or_default(),
        }
    }

    /// Create or replace the override prose for a title.
    pub fn set(&self, title: &str, prose: &str) -> std::io::Result<()> {
        let prose = prose.trim();
        if prose.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "guidance prose must not be empty",
            ));
        }
        let file = self.file_for(title)?;
        crate::atomic_fs::create_private_dir_all(&self.root)?;
        crate::atomic_fs::ResolvedPath::resolve_entry(&file)
            .and_then(|path| path.atomic_write_private(format!("{prose}\n").as_bytes()))
            .map_err(io::Error::other)
    }

    /// Remove the operator override for a title, reverting it to the built-in
    /// default. Returns true if a file was removed.
    pub fn reset(&self, title: &str) -> std::io::Result<bool> {
        let file = self.file_for(title)?;
        match std::fs::remove_file(&file) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> BTreeMap<String, String> {
        BTreeMap::from([("publication".to_owned(), "default prose".to_owned())])
    }

    /// Ground title validation with two names that once pointed at the same
    /// file. A second title must never overwrite or reset its neighbor.
    #[test]
    fn a_variant_cannot_replace_another_through_a_lossy_name() {
        let dir = tempfile::tempdir().unwrap();
        let store = GuidanceStore::new(dir.path().into(), defaults());
        store.set("ship-early", "one").unwrap();
        for invalid in ["ship/early", "ship early", "SHIP-EARLY", "", ".."] {
            assert!(store.set(invalid, "two").is_err(), "{invalid}");
            assert!(store.reset(invalid).is_err(), "{invalid}");
        }
        assert_eq!(store.get("ship-early").prose, "one");
    }

    /// The file backing an override can be edited outside the API. Ground
    /// the default-selection rule with an actual empty file in that location.
    #[test]
    fn blank_file_falls_back_and_is_not_reported_as_an_override() {
        let dir = tempfile::tempdir().unwrap();
        let store = GuidanceStore::new(dir.path().into(), defaults());
        store.set("publication", "temporary").unwrap();
        std::fs::write(dir.path().join("publication.md"), "   \n").unwrap();
        let entry = store.get("publication");
        assert_eq!(entry.prose, "default prose");
        assert!(!entry.is_override);
    }

    #[test]
    fn get_returns_builtin_default_when_no_override() {
        let dir = tempfile::tempdir().unwrap();
        let store = GuidanceStore::new(dir.path().into(), defaults());

        let entry = store.get("publication");
        assert_eq!(entry.prose, "default prose");
        assert!(!entry.is_override);
    }

    #[test]
    fn set_creates_override_then_reset_reverts() {
        let dir = tempfile::tempdir().unwrap();
        let store = GuidanceStore::new(dir.path().into(), defaults());

        store.set("publication", "my custom prose").unwrap();
        let entry = store.get("publication");
        assert_eq!(entry.prose, "my custom prose");
        assert!(entry.is_override);

        assert!(store.reset("publication").unwrap());
        let entry = store.get("publication");
        assert_eq!(entry.prose, "default prose");
        assert!(!entry.is_override);
    }

    #[test]
    fn set_rejects_empty_prose() {
        let dir = tempfile::tempdir().unwrap();
        let store = GuidanceStore::new(dir.path().into(), defaults());

        let err = store.set("publication", "   ").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn reset_missing_override_is_false_not_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = GuidanceStore::new(dir.path().into(), defaults());

        assert!(!store.reset("publication").unwrap());
    }

    #[test]
    fn list_includes_defaults_and_operator_titles() {
        let dir = tempfile::tempdir().unwrap();
        let store = GuidanceStore::new(dir.path().into(), defaults());

        // No overrides yet: only the default title.
        let titles: Vec<String> = store.list().into_iter().map(|e| e.title).collect();
        assert_eq!(titles, vec!["publication".to_owned()]);

        // An operator-created title appears alongside defaults.
        store.set("tone", "be terse").unwrap();
        let titles: Vec<String> = store.list().into_iter().map(|e| e.title).collect();
        assert_eq!(titles, vec!["publication".to_owned(), "tone".to_owned()]);
    }
}
