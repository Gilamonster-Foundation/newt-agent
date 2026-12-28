//! Session bootstrap may explicitly replace a Git identity. A later worktree
//! discovery must honor both an existing binding and a cached refusal.
use super::{git_dirs, CachedGitIdentity, GitDirPair};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

static CACHE: LazyLock<IdentityCache> = LazyLock::new(IdentityCache::default);

#[derive(Default)]
struct IdentityCache(Mutex<State>);

#[derive(Default)]
struct State {
    entries: HashMap<PathBuf, Option<CachedGitIdentity>>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pending: std::collections::VecDeque<(PathBuf, std::sync::Weak<super::BoundGitIdentity>)>,
}

enum Binding {
    Bootstrap,
    Once,
}

impl IdentityCache {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn get(&self, workspace: &Path) -> Option<CachedGitIdentity> {
        self.lock().entries.get(workspace).cloned().flatten()
    }

    fn record(&self, workspace: &Path, resolved: Option<GitDirPair>, binding: Binding) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.retire_missing();

        let mut state = self.lock();
        if matches!(binding, Binding::Once) && state.entries.contains_key(workspace) {
            return;
        }
        let identity = resolved.and_then(CachedGitIdentity::acquire);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(id) = &identity {
            // The process cwd can change. Only revisit absolute workspace names.
            if workspace.is_absolute() {
                state
                    .pending
                    .push_back((workspace.to_owned(), std::sync::Arc::downgrade(&id.held)));
            }
        }
        state.entries.insert(workspace.to_owned(), identity);
    }

    /// A deleted workspace cannot use its original Git admin directory.
    /// Rotate a bounded sample on registration, never on a grant lookup.
    /// Probe both names outside the lock. Retain the binding on any other
    /// error, a renamed admin directory within a live workspace, or an
    /// outstanding reader. A weak queue entry never keeps a handle open.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn retire_missing(&self) {
        use std::sync::Arc;
        let sample = {
            let mut state = self.lock();
            let count = state.pending.len().min(4);
            state.pending.drain(..count).collect::<Vec<_>>()
        };
        for (workspace, prior) in sample {
            let Some(held) = prior.upgrade() else {
                continue;
            };
            let missing = |path: &Path| {
                std::fs::symlink_metadata(path)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            };
            let gone = missing(&workspace) && missing(&held.git_dir);
            let mut state = self.lock();
            let Some(slot) = state.entries.get_mut(&workspace) else {
                continue;
            };
            // A new explicit bootstrap may have replaced this binding while
            // the lock was released. Its own queue entry covers it.
            if !slot.as_ref().is_some_and(|id| Arc::ptr_eq(&id.held, &held)) {
                continue;
            }
            // Only the cache and this temporary probe own the identity.
            if gone && Arc::strong_count(&held) == 2 {
                *slot = None;
            } else {
                state.pending.push_back((workspace, prior));
            }
        }
    }
}

pub(super) fn prime_identity_cache(workspace: &Path, resolved: Option<GitDirPair>) {
    CACHE.record(workspace, resolved, Binding::Bootstrap);
}

pub(super) fn cached_identity(workspace: &Path) -> Option<CachedGitIdentity> {
    CACHE.get(workspace)
}

/// #3370: build requests need Git metadata reads for a recorded worktree.
pub(crate) fn bind_identity_once(workspace: &Path) {
    CACHE.record(workspace, git_dirs(workspace), Binding::Once);
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn admin(workspace: &Path) -> Option<GitDirPair> {
        let dir = workspace.join(".git");
        std::fs::create_dir_all(&dir).unwrap();
        Some((dir.clone(), dir))
    }

    /// #2835 and #3370: each completed fixture previously left four directory
    /// handles in the cache for the rest of the process. Observe the actual
    /// owner, independently of other tests and the host's descriptor limit.
    #[test]
    fn removed_worktrees_release_handles_but_keep_refusals() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let cache = IdentityCache::default();
        let live = root.join("live");
        cache.record(&live, admin(&live), Binding::Bootstrap);
        let original = Arc::downgrade(&cache.get(&live).unwrap().held);
        let mut removed = Vec::new();
        for i in 0..12 {
            let task = root.join(format!("task-{i}"));
            cache.record(&task, admin(&task), Binding::Once);
            let held = Arc::downgrade(&cache.get(&task).unwrap().held);
            std::fs::remove_dir_all(&task).unwrap();
            removed.push((task, held));
        }
        let next = root.join("next");
        cache.record(&next, admin(&next), Binding::Bootstrap);
        for (task, held) in removed {
            assert!(held.upgrade().is_none(), "retained {}", task.display());
            cache.record(&task, admin(&task), Binding::Once);
            assert!(cache.get(&task).is_none(), "a retired path was rebound");
        }
        assert!(Arc::ptr_eq(
            &cache.get(&live).unwrap().held,
            &original.upgrade().unwrap()
        ));
    }

    #[test]
    fn missing_admin_alone_and_an_outstanding_reader_retain_the_binding() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let cache = IdentityCache::default();
        let task = root.join("task");
        cache.record(&task, admin(&task), Binding::Once);
        let held = Arc::downgrade(&cache.get(&task).unwrap().held);
        std::fs::remove_dir(task.join(".git")).unwrap();
        cache.retire_missing();
        let reader = cache.get(&task).expect("workspace still exists");
        std::fs::remove_dir(&task).unwrap();
        cache.retire_missing();
        assert!(Arc::ptr_eq(&cache.get(&task).unwrap().held, &reader.held));
        drop(reader);
        cache.retire_missing();
        assert!(held.upgrade().is_none());
    }

    #[test]
    fn linked_admin_survives_until_removed_and_only_bootstrap_may_replace_it() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let cache = IdentityCache::default();
        let task = root.join("checkout");
        let admin_root = root.join("repository");
        std::fs::create_dir(&task).unwrap();
        cache.record(&task, admin(&admin_root), Binding::Once);
        let original = Arc::downgrade(&cache.get(&task).unwrap().held);
        std::fs::remove_dir(&task).unwrap();
        cache.retire_missing();
        assert!(original.upgrade().is_some());

        std::fs::remove_dir_all(&admin_root).unwrap();
        cache.retire_missing();
        assert!(original.upgrade().is_none());
        cache.record(&task, admin(&task), Binding::Once);
        assert!(cache.get(&task).is_none());
        cache.record(&task, admin(&task), Binding::Bootstrap);
        let current = cache.get(&task).unwrap();
        assert_eq!(current.held.git_dir, task.join(".git"));

        // A later explicit binding owns its own entry even if an earlier
        // registration still has an active reader.
        cache.record(&task, admin(&admin_root), Binding::Bootstrap);
        cache.retire_missing();
        let replacement = cache.get(&task).unwrap();
        assert!(!Arc::ptr_eq(&replacement.held, &current.held));
        assert_eq!(replacement.held.git_dir, admin_root.join(".git"));
    }

    #[test]
    fn one_registration_inspects_at_most_four_bindings() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let cache = IdentityCache::default();
        let mut held = Vec::new();
        for n in 0..6 {
            let path = root.join(n.to_string());
            cache.record(&path, admin(&path), Binding::Bootstrap);
            held.push(Arc::downgrade(&cache.get(&path).unwrap().held));
        }
        temp.close().unwrap();
        cache.retire_missing();
        assert_eq!(held.iter().filter(|id| id.upgrade().is_some()).count(), 2);
        cache.retire_missing();
        assert!(held.iter().all(|id| id.upgrade().is_none()));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:09 EST | Date: 2026-12-27
