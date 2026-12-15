//! The one way an `approve.toml` entry is removed: under the file's lock,
//! after a dated owner-only backup, every other entry kept with its fields and
//! signature (so every other signature still verifies). The file is rewritten,
//! so hand formatting and comments are not kept; the backup has them. Removal
//! only narrows authority, so it needs no signature. `newt doctor --fix`
//! (stale pruning) and `/ocap audit` (operator-picked removal) both call
//! [`remove_approve_entries`].

use crate::ocap_store::{self, CapabilityClass, PolicyFile};
use anyhow::{Context, Result};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// What each refusal says: the caller names its own recovery (`newt doctor
/// --fix` and `/ocap audit` do not share one).
pub struct Wording<'a> {
    pub unavailable: &'a str,
    pub changed: &'a str,
    pub backup: &'a str,
}

impl Wording<'static> {
    /// `newt doctor --fix`'s own text, unchanged by the move.
    pub const DOCTOR: Self = Self {
        unavailable: DOCTOR_UNAVAILABLE,
        changed:
            "approve.toml changed during confirmation; nothing pruned, rerun newt doctor --fix",
        backup: "backup could not be durably published; nothing pruned",
    };
}

const DOCTOR_UNAVAILABLE: &str = "durable-grant --fix is report-only on Windows: owner-only backup access is not supported; nothing changed";

/// Why durable removal is unavailable on this platform, if it is.
pub fn removal_unavailable_reason() -> Option<&'static str> {
    cfg!(windows).then_some(DOCTOR_UNAVAILABLE)
}

/// Retain exact prior operator bytes, privately and durably, before replacement.
/// The date is only a backup locator; content identities decide what was approved.
pub fn save_backup(
    destination: &Path,
    current: &str,
    sync_backup: impl FnOnce(&Path) -> Result<()>,
) -> Result<PathBuf> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let backup = destination.with_file_name(format!(
        "{}.backup-{}-{now}",
        destination
            .file_name()
            .context("backup destination has no file name")?
            .to_string_lossy(),
        chrono::Local::now().format("%Y-%m-%d")
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut saved = options.open(&backup)?;
    saved.write_all(current.as_bytes())?;
    saved.sync_all()?;
    // Persist the backup's name before replacement can commit the new policy.
    // The injected operation is the same parent-sync primitive used by atomic_fs.
    sync_backup(&backup)?;
    Ok(backup)
}

/// Remove the selected `(class, index)` entries of `approve.toml`.
///
/// `expected` is the text the operator reviewed; a file that changed since is
/// refused. `recheck` runs under the lock on each entry's target (class, target)
/// and may veto the whole removal. Returns the backup path.
pub fn remove_approve_entries(
    config_path: &Path,
    expected: &str,
    selected: &[(CapabilityClass, usize)],
    recheck: impl Fn(CapabilityClass, &str) -> Result<()>,
    sync_backup: impl FnOnce(&Path) -> Result<()>,
    words: &Wording<'_>,
) -> Result<PathBuf> {
    if removal_unavailable_reason().is_some() {
        anyhow::bail!("{}", words.unavailable);
    }
    let (destination, _lock) = ocap_store::lock_approve_file(config_path)?;
    let current = std::fs::read_to_string(destination.as_path())?;
    anyhow::ensure!(current == expected, "{}", words.changed);
    let mut file = PolicyFile::parse(&current).map_err(anyhow::Error::msg)?;
    // Remove from the back of each original array so a prior removal cannot
    // silently select its neighbor; a repeated index removes one entry once.
    let mut selected = selected.to_vec();
    let rank = |class: CapabilityClass| match class {
        CapabilityClass::Fs => 0,
        CapabilityClass::Exec => 1,
        CapabilityClass::Net => 2,
    };
    selected.sort_by_key(|&(class, index)| (rank(class), index));
    selected.dedup();
    for &(class, index) in selected.iter().rev() {
        let target = match class {
            CapabilityClass::Fs => &file.fs.get(index).context("filesystem entry changed")?.path,
            CapabilityClass::Exec => {
                &file
                    .exec
                    .get(index)
                    .context("executable entry changed")?
                    .target
            }
            CapabilityClass::Net => &file.net.get(index).context("network entry changed")?.host,
        };
        recheck(class, target)?;
        match class {
            CapabilityClass::Fs => drop(file.fs.remove(index)),
            CapabilityClass::Exec => drop(file.exec.remove(index)),
            CapabilityClass::Net => drop(file.net.remove(index)),
        }
    }
    let rewritten = file.to_toml().map_err(anyhow::Error::msg)?;
    let backup = save_backup(destination.as_path(), &current, sync_backup)
        .with_context(|| words.backup.to_owned())?;
    destination.atomic_write(rewritten.as_bytes())?;
    Ok(backup)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;
    #[cfg(unix)]
    use crate::ocap_store::ExecEntry;

    #[cfg(unix)]
    fn file(targets: &[&str]) -> String {
        let mut file = PolicyFile::default();
        for (n, target) in targets.iter().enumerate() {
            file.exec.push(ExecEntry {
                target: (*target).into(),
                note: None,
                granted: None,
                by: None,
                sig: Some(format!("{n:02x}")),
            });
        }
        file.to_toml().unwrap()
    }

    #[cfg(unix)]
    fn setup(text: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config.toml");
        let store = temp.path().join("ocap").join("approve.toml");
        std::fs::create_dir(store.parent().unwrap()).unwrap();
        std::fs::write(&store, text).unwrap();
        (temp, config, store)
    }

    #[cfg(unix)]
    #[test]
    fn removal_keeps_other_entries_and_their_signatures_and_backs_up_the_old_file() {
        let original = file(&["cargo", "ls", "git"]);
        let (_temp, config, store) = setup(&original);
        let backup = remove_approve_entries(
            &config,
            &original,
            &[(CapabilityClass::Exec, 1)],
            |_, _| Ok(()),
            |_| Ok(()),
            &Wording::DOCTOR,
        )
        .unwrap();
        let left = PolicyFile::parse(&std::fs::read_to_string(&store).unwrap()).unwrap();
        let kept: Vec<_> = left
            .exec
            .iter()
            .map(|e| (&*e.target, e.sig.clone()))
            .collect();
        assert_eq!(
            kept,
            vec![
                ("cargo", Some("00".to_string())),
                ("git", Some("02".to_string()))
            ]
        );
        assert_eq!(std::fs::read_to_string(backup).unwrap(), original);
    }

    #[cfg(unix)]
    #[test]
    fn a_vetoing_recheck_or_changed_file_removes_nothing() {
        let original = file(&["cargo"]);
        let (_temp, config, store) = setup(&original);
        let veto = remove_approve_entries(
            &config,
            &original,
            &[(CapabilityClass::Exec, 0)],
            |_, _| anyhow::bail!("vetoed"),
            |_| Ok(()),
            &Wording::DOCTOR,
        );
        assert!(veto.unwrap_err().to_string().contains("vetoed"));
        let stale = remove_approve_entries(
            &config,
            "# not what was reviewed\n",
            &[(CapabilityClass::Exec, 0)],
            |_, _| Ok(()),
            |_| Ok(()),
            &Wording::DOCTOR,
        );
        assert!(stale
            .unwrap_err()
            .to_string()
            .contains("rerun newt doctor --fix"));
        assert_eq!(std::fs::read_to_string(store).unwrap(), original);
    }

    /// #3684 review r1 P3-11: a repeated or unsorted selection removes each
    /// named entry once, not its neighbour.
    #[cfg(unix)]
    #[test]
    fn a_repeated_selection_removes_one_entry_once() {
        let original = file(&["cargo", "ls", "git"]);
        let (_temp, config, store) = setup(&original);
        remove_approve_entries(
            &config,
            &original,
            &[
                (CapabilityClass::Exec, 1),
                (CapabilityClass::Exec, 1),
                (CapabilityClass::Exec, 0),
            ],
            |_, _| Ok(()),
            |_| Ok(()),
            &Wording::DOCTOR,
        )
        .unwrap();
        let left = PolicyFile::parse(&std::fs::read_to_string(&store).unwrap()).unwrap();
        let targets: Vec<_> = left.exec.iter().map(|e| e.target.as_str()).collect();
        assert_eq!(targets, ["git"]);
    }
}
