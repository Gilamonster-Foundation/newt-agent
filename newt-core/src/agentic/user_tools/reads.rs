//! Hold the approved read objects for a brief. Losing a name never
//! reassigns the grant to another object at the same path.

use super::*;

/// Two separately bound sets of operating-system handles have independent
/// lifetimes. Clones share the handles until the last owner drops them.
#[derive(Clone, Default)]
pub(super) struct Reads(Arc<Vec<crate::sandbox_seam::HeldReadRoot>>);

impl PartialEq for Reads {
    fn eq(&self, rhs: &Self) -> bool {
        Arc::ptr_eq(&self.0, &rhs.0)
    }
}

impl Eq for Reads {}

impl Reads {
    #[cfg(all(feature = "confine", target_os = "linux"))]
    pub(super) fn bind(root: &Path, grant: &Caveats) -> Result<Self, String> {
        use std::os::unix::fs::MetadataExt;
        const INVALID: &str = "could not pin the declared read roots";
        let Scope::Only(paths) = &grant.fs_read else {
            return Err(INVALID.into());
        };
        if paths.is_empty() {
            return Ok(Self::default());
        }
        let workspace = crate::fs_cap::WorkspaceDir::open_root(root).map_err(|_| INVALID)?;
        let mut held = Vec::new();
        for name in paths {
            let path = Path::new(name);
            let rel = path.strip_prefix(root).map_err(|_| INVALID)?;
            let file = if rel.as_os_str().is_empty() {
                workspace.open(Path::new("."))
            } else if path.is_dir() {
                workspace
                    .open_dir(rel)
                    .and_then(|dir| dir.open(Path::new(".")))
            } else {
                workspace.open_regular(rel, true)
            }
            .map_err(|_| INVALID)?;
            let meta = file.metadata().map_err(|_| INVALID)?;
            if (!meta.is_dir() && meta.nlink() != 1)
                || !path.canonicalize().is_ok_and(|current| current == path)
            {
                return Err(INVALID.into());
            }
            held.push(
                crate::sandbox_seam::HeldReadRoot::bind(name.clone(), file.into())
                    .map_err(|_| INVALID)?,
            );
        }
        Ok(Self(Arc::new(held)))
    }

    #[cfg(not(all(feature = "confine", target_os = "linux")))]
    pub(super) fn bind(_: &Path, _: &Caveats) -> Result<Self, String> {
        // Pure schema construction is portable. The runner is not exposed
        // on a platform without a matching execution policy.
        Ok(Self::default())
    }

    pub(super) fn still_present(&self) -> bool {
        #[cfg(all(feature = "confine", target_os = "linux"))]
        for root in self.0.iter() {
            let Ok(copy) = root.fd().try_clone_to_owned() else {
                return false;
            };
            if crate::sandbox_seam::HeldReadRoot::bind(root.provenance(), copy).is_err() {
                return false;
            }
        }
        true
    }

    pub(super) fn handles(&self) -> impl Iterator<Item = crate::sandbox_seam::HeldReadRoot> + '_ {
        self.0.iter().cloned()
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:42 EST | Date: 2026-12-26
