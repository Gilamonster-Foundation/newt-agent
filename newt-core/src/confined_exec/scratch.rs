#[allow(unused_imports)]
use super::*;

/// A build's unique temporary directory under a private managed base outside
/// Git worktrees, or the explicit operator override. The Build gate admits its
/// workspace-specific root before the executor creates anything. The existing
/// execution lease retains scratch through completion and cancellation.
#[must_use]
pub fn build_scratch_dir(workspace: &Path) -> PathBuf {
    scratch_dir_under(workspace, Some(crate::scratch::build_scratch_base()))
}

/// The stable per-workspace scratch root used by Build requests and their run
/// directories. This only plans a path; allocation remains after admission.
/// An explicit operator Build scratch override is reflected in this path and
/// still needs coverage by the caller's authority.
#[must_use]
pub fn build_scratch_root(workspace: &Path) -> PathBuf {
    operator_build_scratch_root(workspace, Some(crate::scratch::build_scratch_base()))
        .expect("the Build scratch base is always configured or managed")
}

pub(super) fn scratch_dir_under(workspace: &Path, base: Option<PathBuf>) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    operator_build_scratch_root(workspace, base)
        .unwrap_or_else(|| workspace.join("target").join("tmp"))
        .join(format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
}

/// Stable per-workspace root, so the fence can grant it before any run exists.
/// Managed defaults use a compact locator; explicit bases retain the full CID.
pub(super) fn operator_build_scratch_root(
    workspace: &Path,
    base: Option<PathBuf>,
) -> Option<PathBuf> {
    base.map(|base| {
        let identity =
            content_addressable::RawContentId::from_content(workspace.to_string_lossy().as_bytes());
        crate::scratch::managed_build_partition(&base, &identity)
            .unwrap_or_else(|| base.join(identity.to_string()))
    })
}

/// A run's private scratch directory. [`ScratchDir::create`] makes it owner-only
/// and refuses if the path already exists (so a pre-planted directory or
/// symlink is never followed or reused); `Drop` removes exactly that directory,
/// then the `tmp` and `target` parents only if they are left empty.
#[cfg(any(test, feature = "confine"))]
pub(crate) struct ScratchDir {
    pub(super) path: PathBuf,
    /// `target/` did not exist before this run created it.
    pub(super) created_target: bool,
    pub(super) managed: Option<crate::scratch::ManagedRun>,
}

#[cfg(any(test, feature = "confine"))]
impl ScratchDir {
    pub(super) fn create(path: &Path) -> std::io::Result<Self> {
        if let Some(managed) = crate::scratch::acquire_build_run(path)? {
            return Ok(Self {
                path: path.to_owned(),
                created_target: false,
                managed: Some(managed),
            });
        }
        let tmp = path.parent().unwrap_or(path);
        let target = tmp.parent().unwrap_or(tmp);
        let created_target = !target.exists();
        // `create_dir`, not `create_dir_all`: the workspace (or the operator's
        // base) must already exist. A missing one is a refusal, never created.
        match std::fs::create_dir(target) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        Self::private_dir(tmp, false)?;
        Self::private_dir(path, true)?;
        Ok(Self {
            path: path.to_path_buf(),
            created_target,
            managed: None,
        })
    }

    /// Make one directory, owner-only on unix. `exclusive`: fail if it exists.
    pub(super) fn private_dir(dir: &Path, exclusive: bool) -> std::io::Result<()> {
        #[cfg(unix)]
        let builder = {
            let mut builder = std::fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder
        };
        #[cfg(not(unix))]
        let builder = std::fs::DirBuilder::new();
        match builder.create(dir) {
            Err(error) if !exclusive && error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            other => other,
        }
    }
}

#[cfg(any(test, feature = "confine"))]
impl Drop for ScratchDir {
    fn drop(&mut self) {
        if self.managed.is_some() {
            return;
        }
        // Never follow a link: only a real directory is removed.
        if std::fs::symlink_metadata(&self.path).is_ok_and(|m| m.is_dir()) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
        if let Some(tmp) = self.path.parent() {
            let _ = std::fs::remove_dir(tmp);
            if self.created_target {
                if let Some(target) = tmp.parent() {
                    let _ = std::fs::remove_dir(target);
                }
            }
        }
    }
}

/// A session's private temp dir under the managed base (outside every git work
/// tree, owner-only), held for the session's lifetime and removed when it ends.
/// The interactive session gets its own partition because the smart harness
/// refuses grants under a model-writable parent. An ordinary member can only
/// use a directory inside its already approved Build partition.
#[cfg(any(test, feature = "confine"))]
pub struct SessionScratchDir {
    dir: ScratchDir,
}

#[cfg(any(test, feature = "confine"))]
impl SessionScratchDir {
    /// Where the session's temp dir goes. `session` is a relative path, so it
    /// is never a workspace's build identity.
    pub(super) fn plan() -> PathBuf {
        scratch_dir_under(
            Path::new("session"),
            Some(crate::scratch::build_scratch_base()),
        )
    }

    /// Create the session's temp dir, owner-only.
    pub fn create() -> std::io::Result<Self> {
        ScratchDir::create(&Self::plan()).map(|dir| Self { dir })
    }

    /// Hold a member's command temp directory under its own Build grant.
    /// Check the final role and session policy before allocating anything.
    pub fn create_for_member(
        workspace: &Path,
        writes: &Scope<String>,
    ) -> std::io::Result<Option<Self>> {
        let root = build_scratch_root(workspace);
        if !newt_policy::caveats::permits_path(writes, &root.to_string_lossy()) {
            return Ok(None);
        }
        ScratchDir::create(&build_scratch_dir(workspace)).map(|dir| Some(Self { dir }))
    }

    /// The temp dir's path, the value published as `TMPDIR`.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.dir.path
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:47 EST | Date: 2026-12-25
