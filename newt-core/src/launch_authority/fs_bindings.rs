use std::collections::BTreeMap;
use std::future::Future;

use newt_policy::caveats::{canonical_grant_root, Caveats, Scope};

type Targets = BTreeMap<String, String>;

/// Session-local spellings for confined spawns. Only the operator's launch
/// policy may supply bindings. The signed Caveats continue to contain names.
#[derive(Clone, Debug, Default)]
pub struct LaunchFsBindings {
    read: Targets,
    write: Targets,
}

tokio::task_local! {
    static ACTIVE: LaunchFsBindings;
}

impl LaunchFsBindings {
    /// Capture before adding approvals or accepting a delegated ceiling.
    pub fn bind(launch: &Caveats) -> Self {
        fn resolve(scope: &Scope<String>, seen: &Targets) -> Targets {
            let Scope::Only(roots) = scope else {
                return Targets::new();
            };
            roots
                .iter()
                .map(|name| {
                    let target = seen
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| canonical_grant_root(name));
                    (name.clone(), target)
                })
                .collect()
        }
        // Even an unchanged read spelling has a captured target. Directory
        // checks must distinguish it from a later, unbound approval.
        let read = resolve(&launch.fs_read, &Targets::new());
        let mut write = resolve(&launch.fs_write, &read);
        write.retain(|name, target| name != target);
        Self { read, write }
    }

    /// Forget a launch root when the session drops it. A later approval for
    /// its spelling cannot recover its former binding.
    pub fn retain(&mut self, base: &Caveats) {
        for (bindings, scope) in [
            (&mut self.read, &base.fs_read),
            (&mut self.write, &base.fs_write),
        ] {
            if let Scope::Only(roots) = scope {
                bindings.retain(|name, _| roots.contains(name));
            }
        }
    }

    /// Install the launching session's bindings only while polling its work.
    pub fn scope<F: Future>(&self, future: F) -> impl Future<Output = F::Output> + use<F> {
        ACTIVE.scope(self.clone(), future)
    }

    /// Apply the same session context to a synchronous startup check.
    pub fn scope_sync<R>(&self, check: impl FnOnce() -> R) -> R {
        ACTIVE.sync_scope(self.clone(), check)
    }

    /// A caller outside a bound session passes all grant names through.
    pub fn current() -> Self {
        ACTIVE.try_with(Clone::clone).unwrap_or_default()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.read.is_empty() && self.write.is_empty()
    }

    fn project(scope: &mut Scope<String>, bindings: &Targets) {
        if let Scope::Only(roots) = scope {
            if !bindings.is_empty() {
                *roots = std::mem::take(roots)
                    .into_iter()
                    .map(|name| bindings.get(&name).cloned().unwrap_or(name))
                    .collect();
            }
        }
    }

    /// Compare captured read targets physically. For the remaining names the
    /// caller applies its original directory check (command start or cd fold).
    pub(crate) fn permits_read_directory(
        &self,
        scope: &Scope<String>,
        target: &std::path::Path,
        unbound: impl FnOnce(&Scope<String>) -> bool,
    ) -> bool {
        if self.read.is_empty() {
            return unbound(scope);
        }
        let Scope::Only(roots) = scope else {
            return true;
        };
        let bound = Scope::only(roots.iter().filter_map(|name| self.read.get(name).cloned()));
        target
            .to_str()
            .is_some_and(|path| newt_policy::caveats::covers_path(&bound, path))
            || unbound(&Scope::only(
                roots
                    .iter()
                    .filter(|name| !self.read.contains_key(*name))
                    .cloned(),
            ))
    }

    /// Project only exact members of the effective grant, on their own axis.
    /// This operation performs no filesystem lookup.
    pub fn for_spawn(&self, mut effective: Caveats) -> Caveats {
        Self::project(&mut effective.fs_read, &self.read);
        Self::project(&mut effective.fs_write, &self.write);
        effective
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ground the missing-name fallback in a root created after the grant.
    #[test]
    fn a_missing_launch_root_keeps_its_spelling_at_spawn() {
        let temp = tempfile::tempdir().unwrap();
        let existing = dunce::canonicalize(temp.path()).unwrap();
        let root = existing.join("leaf");
        let spelling = existing.join(".").join("leaf").to_str().unwrap().to_owned();
        let mut launch = Caveats::top();
        newt_policy::caveats::lock_fs_to_workspace(&mut launch, &spelling, &[], &[]);
        let bindings = LaunchFsBindings::bind(&launch);
        std::fs::create_dir(root).unwrap();
        assert_eq!(bindings.for_spawn(launch.clone()), launch);
    }
}
