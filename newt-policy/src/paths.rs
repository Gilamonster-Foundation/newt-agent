//! Path normalisation for authority admission: a lexical form and an
//! existing-ancestor-resolved form, with no filesystem effects.
//!
//! Moved out of `config::smart_harness` (#3140) so the policy layer can use
//! them without the config module.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub fn normalize_path(path: &Path) -> anyhow::Result<PathBuf> {
    let path = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("frame authority paths must have lossless UTF-8 names"))?;
    Ok(crate::caveats::lexically_normalize(path))
}

/// Resolve existing ancestors without creating paths named by untrusted grants.
/// Unlike ResolvedPath's write setup, admission must have no filesystem effects.
pub fn resolve_uncreated_path(path: &Path) -> anyhow::Result<PathBuf> {
    resolve_with(path, Path::canonicalize)
}

fn resolve_with(
    path: &Path,
    canonicalize: impl Fn(&Path) -> std::io::Result<PathBuf>,
) -> anyhow::Result<PathBuf> {
    for ancestor in path.ancestors() {
        let metadata = match std::fs::symlink_metadata(ancestor) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        // A parallel build can remove its scratch directory between the two
        // lookups. Only a directory whose name disappeared can be skipped.
        let vanished = |error: &std::io::Error| {
            error.kind() == ErrorKind::NotFound
                && metadata.is_dir()
                && std::fs::symlink_metadata(ancestor)
                    .is_err_and(|e| e.kind() == ErrorKind::NotFound)
        };
        let resolved = match canonicalize(ancestor) {
            Err(error) if vanished(&error) => continue,
            result => result?,
        };
        return normalize_path(&resolved.join(path.strip_prefix(ancestor)?));
    }
    anyhow::bail!("frame authority path has no existing ancestor")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A concurrent build released its scratch base after the metadata
    /// lookup. A planned partition must still resolve without creating it.
    #[test]
    fn resolve_a_planned_partition_during_scratch_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("scratch");
        std::fs::create_dir(&base).unwrap();
        let partition = base.join("workspace");
        let resolved = resolve_with(&partition, |entry| {
            if entry == base {
                std::fs::remove_dir(entry).unwrap();
            }
            entry.canonicalize()
        })
        .unwrap();
        assert!(!base.exists());
        assert_eq!(resolved, resolve_uncreated_path(&partition).unwrap());
        assert!(!base.exists());
    }

    /// A failed lookup alone cannot make an existing directory optional.
    #[test]
    fn keep_resolution_errors_for_existing_directories() {
        let root = tempfile::tempdir().unwrap();
        let error = resolve_with(root.path(), |entry| {
            if entry == root.path() {
                Err(ErrorKind::NotFound.into())
            } else {
                entry.canonicalize()
            }
        })
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            ErrorKind::NotFound
        );
    }

    /// Losing the directory cannot hide a different failure.
    #[test]
    fn preserve_access_errors_during_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("scratch");
        std::fs::create_dir(&base).unwrap();
        let error = resolve_with(&base, |entry| {
            if entry == base {
                std::fs::remove_dir(entry).unwrap();
                return Err(ErrorKind::PermissionDenied.into());
            }
            entry.canonicalize()
        })
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            ErrorKind::PermissionDenied
        );
    }

    /// A dangling link has a name on disk and must still fail resolution.
    #[cfg(unix)]
    #[test]
    fn a_dangling_link_is_not_a_future_build_directory() {
        let root = tempfile::tempdir().unwrap();
        let link = root.path().join("alias");
        std::os::unix::fs::symlink("missing", &link).unwrap();
        assert!(resolve_uncreated_path(&link.join("workspace")).is_err());
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 20:08 EST | Date: 2026-12-27
