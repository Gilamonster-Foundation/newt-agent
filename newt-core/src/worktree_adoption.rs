//! Session worktree adoption and original-checkout protection (#2733, #2757).
//! Explicit destination approval can relocate workspace access for the task;
//! paths remain runtime locators, never persisted identities.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "worktree_destination.rs"]
mod destination;

use crate::{Caveats, Scope};
use std::path::{Path, PathBuf};

/// Text prepared from the Git range named in its body. Only the shepherd
/// supplies this draft. The broker binds it to the task's observed push.
#[derive(Debug, Clone)]
pub struct ShepherdDraft {
    pub base: String,
    pub oid: String,
    pub body: String,
}

/// Display a task locator literally in model/operator Markdown (#2783).
/// Simplification is presentation-only; stored paths retain their authority identity.
pub(crate) fn task_path_literal(path: &Path) -> String {
    let path = dunce::simplified(path).to_string_lossy();
    let longest = path.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let delimiter = "`".repeat(longest + 1);
    let pad = if path.starts_with('`')
        || path.ends_with('`')
        || (path.starts_with(' ') && path.ends_with(' ') && !path.chars().all(|c| c == ' '))
    {
        " "
    } else {
        ""
    };
    format!("{delimiter}{pad}{path}{pad}{delimiter}")
}

// Ephemeral broker evidence. The path is a worktree locator and the PR URL is
// a forge selector. Never promote reports, model prose or local refs to this state.
#[cfg(feature = "confine")]
#[derive(Debug, Default)]
struct TaskPublications {
    pushes: std::collections::BTreeMap<(PathBuf, String, String), String>,
    pull_requests: std::collections::BTreeMap<(PathBuf, String), String>,
}

/// A task checkout created by the harness. A shepherd plan may have selected
/// an independent repository nested in the session workspace.
#[derive(Debug, Clone)]
struct TaskWorktree {
    path: PathBuf,
    branch: String,
    repository: Option<PathBuf>,
}

/// Owned by a session, shared across turns; a fresh task starts empty.
#[derive(Debug, Default)]
pub struct WorktreeSession {
    adopted: std::sync::Mutex<Option<AdoptedWorktree>>,
    pub(crate) report: std::sync::Arc<std::sync::Mutex<crate::agentic::observed_report::State>>,
    // Advisory working state, independent of whether confinement is armed.
    task_worktree: std::sync::Mutex<Option<TaskWorktree>>,
    shepherd_draft: std::sync::Mutex<Option<(PathBuf, String, ShepherdDraft)>>,
    // One-shot action progress, independent of whether confinement is armed.
    adoption_progress_pending: std::sync::atomic::AtomicBool,
    pub(crate) command_cwd_notice_shown: std::sync::atomic::AtomicBool,
    pub(crate) publish_early: std::sync::Mutex<crate::agentic::publish_early::State>,
    #[cfg(feature = "confine")]
    publications: std::sync::Mutex<TaskPublications>,
}
impl WorktreeSession {
    /// Explicit operator lift, also used at the existing new-task boundary.
    pub fn lift(&self) {
        *self.report.lock().expect("report state") = Default::default();
        *self.adopted.lock().expect("worktree session lock") = None;
        *self.task_worktree.lock().expect("worktree hint lock") = None;
        *self.shepherd_draft.lock().expect("shepherd draft lock") = None;
        #[cfg(feature = "confine")]
        if let Ok(mut publications) = self.publications.lock() {
            *publications = TaskPublications::default();
        }
        self.adoption_progress_pending
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.command_cwd_notice_shown
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(feature = "confine")]
    pub(crate) fn record_broker_push(&self, task: &Path, outcome: &crate::git_staging::Outcome) {
        if let crate::git_staging::Outcome::RemoteDeleted {
            owner,
            name,
            branch,
            ..
        } = outcome
        {
            if let Ok(mut publications) = self.publications.lock() {
                let repo = format!("{owner}/{name}").to_ascii_lowercase();
                publications
                    .pushes
                    .retain(|(_, source, head), _| source != &repo || head != branch);
            }
            return;
        }
        if let crate::git_staging::Outcome::Pushed {
            oid,
            owner,
            name,
            branch,
        } = outcome
        {
            if let Ok(mut publications) = self.publications.lock() {
                let repo = format!("{owner}/{name}").to_ascii_lowercase();
                publications
                    .pushes
                    .insert((task.into(), repo, branch.clone()), oid.clone());
            }
        }
    }

    #[cfg(feature = "confine")]
    pub(crate) fn record_broker_create(
        &self,
        task: &Path,
        repo: &str,
        branch: &str,
        outcome: &crate::git_staging::Outcome,
    ) {
        let crate::git_staging::Outcome::PrCreated { url } = outcome else {
            return;
        };
        let Some(url) = crate::git_staging::validate_pr_url(url) else {
            return;
        };
        let repo = repo.to_ascii_lowercase();
        let url = url.to_ascii_lowercase();
        if !url.starts_with(&format!("https://github.com/{repo}/pull/")) {
            return;
        }
        if let Ok(mut publications) = self.publications.lock() {
            if let Some(oid) = publications
                .pushes
                .get(&(task.into(), repo, branch.into()))
                .cloned()
            {
                publications
                    .pull_requests
                    .entry((task.into(), url))
                    .or_insert(oid);
            }
        }
    }

    #[cfg(feature = "confine")]
    pub(crate) fn merge_head(&self, task: &Path, url: &str) -> Option<String> {
        self.publications
            .lock()
            .ok()?
            .pull_requests
            .get(&(task.into(), url.to_ascii_lowercase()))
            .cloned()
    }

    pub fn record_task_worktree(&self, path: &Path, branch: &str) {
        self.record_worktree(path, branch, None);
    }

    pub fn record_shepherd_worktree(&self, path: &Path, branch: &str, repository: &Path) {
        self.record_worktree(path, branch, Some(repository.to_owned()));
    }

    fn record_worktree(&self, path: &Path, branch: &str, repository: Option<PathBuf>) {
        // A linked worktree the harness made (#3370) gets what a model-made
        // one gets: its Git identity bound, so the build lane (the pre-push
        // hook) can read its admin directory. Reads only; never replaces one.
        if path.join(".git").is_file() {
            crate::git_hardening::bind_identity_once(path);
        }
        let mut task = self.task_worktree.lock().expect("worktree hint lock");
        if task.as_ref().is_none_or(|prior| prior.path != path) {
            self.adoption_progress_pending
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        *task = Some(TaskWorktree {
            path: path.to_owned(),
            branch: branch.to_owned(),
            repository,
        });
    }

    pub fn record_shepherd_draft(&self, path: &Path, branch: &str, draft: ShepherdDraft) {
        *self.shepherd_draft.lock().expect("shepherd draft lock") =
            Some((path.to_owned(), branch.to_owned(), draft));
    }

    #[cfg(feature = "confine")]
    pub(crate) fn pushed_shepherd_body(
        &self,
        task: &Path,
        repo: &str,
        base: &str,
        head: &str,
        oid: &str,
    ) -> Option<String> {
        let draft = self.shepherd_draft.lock().ok()?;
        let (path, branch, draft) = draft.as_ref()?;
        let pushed = self.publications.lock().ok()?;
        let pushed =
            pushed
                .pushes
                .get(&(task.to_owned(), repo.to_ascii_lowercase(), head.to_string()))?;
        (path == task && branch == head && draft.base == base && draft.oid == oid && pushed == oid)
            .then(|| draft.body.clone())
    }
    pub(crate) fn take_adoption_progress(&self) -> bool {
        self.adoption_progress_pending
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }
    pub(crate) fn task_hint(&self) -> Option<String> {
        let task = self.task_worktree.lock().expect("worktree hint lock");
        let task = task.as_ref()?;
        Some(format!(
            "Task worktree: {} (branch {}) — run commands there, not in the original checkout.",
            task_path_literal(&task.path),
            task.branch
        ))
    }
    /// An adopted task (including detached HEAD) cannot fall back to the original
    /// checkout. Advisory hints still require a reciprocal link to THIS repository.
    /// This portable metadata check grants no file authority.
    pub fn task_root(&self, workspace: &Path) -> Result<Option<PathBuf>, String> {
        let adopted = self.snapshot();
        let task = self
            .task_worktree
            .lock()
            .expect("worktree hint lock")
            .clone();
        let Some(path) = adopted
            .as_ref()
            .map(|a| &a.worktree)
            .or_else(|| task.as_ref().map(|t| &t.path))
        else {
            return Ok(None);
        };
        let repository = task
            .as_ref()
            .and_then(|t| t.repository.as_deref())
            .filter(|_| adopted.is_none());
        // A cached nested repository is meaningful only in its original session workspace.
        if repository.is_some_and(|repo| {
            !workspace
                .canonicalize()
                .is_ok_and(|root| repo.canonicalize().is_ok_and(|repo| repo.starts_with(root)))
        }) {
            return Err("the shepherd checkout is outside this session workspace".into());
        }
        match Self::bound_task_root(path, repository.unwrap_or(workspace)) {
            Some(root) => Ok(Some(root)),
            None if adopted.is_some() || repository.is_some() => Err(format!(
                "error: bound task worktree {} cannot be used: its directory or reciprocal Git metadata is missing or invalid for this repository; no command was run. Restore the worktree or ask the operator for /permissions worktree-lift.",
                task_path_literal(path)
            )),
            None => Ok(None),
        }
    }

    pub(crate) fn bound_task_root(path: &Path, workspace: &Path) -> Option<PathBuf> {
        #[cfg(test)]
        if let Ok(root) = tests::TASK_ROOT.try_with(|root| root.borrow().clone()) {
            return root;
        }
        let root = path.canonicalize().ok()?;
        let gitfile = root.join(".git");
        if !std::fs::symlink_metadata(&gitfile).ok()?.is_file() {
            return None;
        }
        let common = common_git_dir(workspace)?;
        let admin = crate::workspace_key::resolve_gitdir_file(&gitfile, &root)?
            .canonicalize()
            .ok()?;
        if !admin.is_dir() || admin.parent()? != common.join("worktrees") {
            return None;
        }
        let backlink = std::fs::read_to_string(admin.join("gitdir")).ok()?;
        if backlink.trim().is_empty()
            || admin.join(backlink.trim()).canonicalize().ok()? != gitfile.canonicalize().ok()?
        {
            return None;
        }
        Some(root)
    }
    pub(crate) fn snapshot(&self) -> Option<AdoptedWorktree> {
        self.adopted.lock().expect("worktree session lock").clone()
    }
    pub(crate) fn adopt(&self, candidate: AdoptedWorktree) {
        let mut state = self.adopted.lock().expect("worktree session lock");
        if state.is_none() {
            *state = Some(candidate);
            self.adoption_progress_pending
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// Shared repository locator for reciprocal task binding and discovery.
pub(crate) fn common_git_dir(workspace: &Path) -> Option<PathBuf> {
    let admin = crate::workspace_key::discover_git_dir(workspace)?
        .canonicalize()
        .ok()?;
    match std::fs::read_to_string(admin.join("commondir")) {
        Ok(text) if !text.trim().is_empty() => admin.join(text.trim()).canonicalize().ok(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(admin),
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct AdoptedWorktree {
    original: PathBuf,
    pub(crate) worktree: PathBuf,
    pub(crate) task_branch: Option<String>,
    common: PathBuf,
    admin: PathBuf,
    protected_branch: Option<String>,
    relocate_workspace_access: bool,
}

fn resolved(path: &Path) -> Option<PathBuf> {
    newt_policy::paths::resolve_uncreated_path(path).ok()
}
fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

impl AdoptedWorktree {
    /// A verified, approved workspace switch carries the original workspace's
    /// access to this task only. Do not replay the one-shot grant or restore an
    /// axis removed by a read-only/deny-all caller. Normal gate ceilings still
    /// apply after this projection; attenuation itself remains narrowing-only.
    pub(crate) fn task_authority(&self, base: &Caveats) -> Caveats {
        let mut out = base.clone();
        if self.relocate_workspace_access {
            for scope in [&mut out.fs_read, &mut out.fs_write] {
                // A worktree a held root already covers needs no root of its
                // own; nested under a writable one it is refused (#3692).
                let task = self.worktree.to_string_lossy();
                let permits = |scope: &Scope<String>, path: &Path| {
                    newt_policy::caveats::permits_path(scope, &path.to_string_lossy())
                };
                if permits(scope, &self.original) && !permits(scope, &self.worktree) {
                    if let Scope::Only(roots) = scope {
                        roots.insert(task.into_owned());
                    }
                }
            }
        }
        out
    }

    pub(crate) fn valid(&self, caveats: &Caveats) -> bool {
        self.worktree.canonicalize().ok().as_ref() == Some(&self.worktree)
            && crate::git_staging::HeldRoots::bind(&caveats.fs_read)
                .ok()
                .and_then(|held| crate::git_staging::discover_git_dirs(&self.worktree, &held).ok())
                .is_some_and(|(common, admin)| common == self.common && admin == self.admin)
    }
    pub(crate) fn protects_branch(&self, branch: &str) -> bool {
        self.protected_branch.as_deref() == Some(branch)
    }

    /// Logical authority for a bounded new-ref operation, never a directory
    /// grant to arbitrary child code. Commits use the existing detached broker.
    pub(crate) fn create_branch(
        &self,
        cwd: &Path,
        branch: &str,
        authority: &Caveats,
    ) -> Result<(), String> {
        let held =
            crate::git_staging::HeldRoots::bind(&authority.fs_read).map_err(|e| e.to_string())?;
        let dirs = crate::git_staging::discover_git_dirs(cwd, &held).map_err(|e| e.to_string())?;
        if !self.valid(authority)
            || dirs != (self.common.clone(), self.admin.clone())
            || !cwd
                .canonicalize()
                .is_ok_and(|p| p.starts_with(&self.worktree))
            || !newt_policy::caveats::permits_path(
                &authority.fs_write,
                &self.worktree.to_string_lossy(),
            )
            || self.protects_branch(branch)
        {
            return Err(self.notice());
        }
        crate::git_hardening::create_worktree_branch(&self.worktree, branch)
    }

    fn exception(&self, path: &Path) -> bool {
        path.starts_with(&self.worktree)
            || path.starts_with(&self.admin)
            || path.starts_with(self.common.join("objects"))
    }
    pub(crate) fn blocked(&self, path: &Path) -> bool {
        resolved(path).is_none_or(|p| {
            (overlap(&p, &self.original) || overlap(&p, &self.common)) && !self.exception(&p)
        })
    }
    pub(crate) fn notice(&self) -> String {
        format!("capability denied: the original checkout is read-only after worktree adoption; write in {} instead. Shared Git config stays read-only; use git -c user.name=… -c user.email=… for per-command identity. Only the operator can lift this with /permissions worktree-lift.", task_path_literal(&self.worktree))
    }
    pub(crate) fn attenuate(&self, authority: &Caveats) -> Caveats {
        let mut out = authority.clone();
        let mut roots = std::collections::BTreeSet::new();
        if let Scope::Only(grants) = &authority.fs_write {
            for root in grants {
                if let Some(path) = resolved(Path::new(root)) {
                    if (!overlap(&path, &self.original) && !overlap(&path, &self.common))
                        || self.exception(&path)
                    {
                        roots.insert(path.to_string_lossy().into_owned());
                    }
                }
            }
        }
        // Split broad authority at only the task checkout and its required Git
        // admin/object roots. Each retained root must already be writable;
        // adoption never adds authority to deny-all or unrelated-only callers.
        // A root a retained grant already covers is not split out again (#3692).
        let retained = Scope::only(roots.iter().cloned());
        for root in [&self.worktree, &self.admin, &self.common.join("objects")] {
            let root = root.to_string_lossy();
            if newt_policy::caveats::permits_path(&authority.fs_write, &root)
                && !newt_policy::caveats::permits_path(&retained, &root)
            {
                roots.insert(root.into_owned());
            }
        }
        out.fs_write = Scope::only(roots);
        out
    }
}

/// Candidate captured BEFORE dispatch. Git output cannot create this evidence.
pub(crate) struct Creation {
    original: PathBuf,
    destination: PathBuf,
    common: PathBuf,
    read: Scope<String>,
    protected_branch: Option<String>,
    relocate_workspace_access: bool,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    path_guard: destination::Destination,
}
impl Creation {
    /// Canonical paths also catch destinations reached through a symlink or -C.
    pub(crate) fn nested_in_original(&self) -> bool {
        self.destination.starts_with(&self.original)
    }

    pub(crate) fn destination(&self) -> &Path {
        &self.destination
    }

    pub(crate) fn repository(&self) -> (&Path, &Path) {
        (&self.original, &self.common)
    }

    /// Only after approval: create the destination through its held parent so
    /// the child fence can bind the destination itself, never its whole parent.
    pub(crate) fn prepare(&mut self, authority: &Caveats) -> Result<(), String> {
        if ![&authority.fs_read, &authority.fs_write]
            .iter()
            .all(|scope| {
                newt_policy::caveats::permits_path(scope, &self.destination.to_string_lossy())
            })
        {
            return Err("worktree destination needs read and write approval".into());
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            self.path_guard.prepare()?;
            self.read = authority.fs_read.clone();
            self.relocate_workspace_access = true;
            Ok(())
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        Err("safe worktree destination preparation is unavailable on this platform".into())
    }

    pub(crate) fn before(original: &Path, destination: &Path, caveats: &Caveats) -> Option<Self> {
        let original = original.canonicalize().ok()?;
        let original = original
            .ancestors()
            .find(|dir| dir.join(".git").exists())?
            .to_path_buf();
        let destination = resolved(destination)?;
        // Existing worktrees, including those created by other sessions, never
        // count as this invocation creating one.
        if destination.join(".git").exists() {
            return None;
        }
        let held = crate::git_staging::HeldRoots::bind(&caveats.fs_read).ok()?;
        let (common, admin) = crate::git_staging::discover_git_dirs(&original, &held).ok()?;
        let head = held.read_to_string(&admin, Path::new("HEAD")).ok()??;
        let protected_branch = if let Some(branch) = head.trim().strip_prefix("ref: refs/heads/") {
            crate::git_staging::validate_branch_name(branch).ok()?;
            Some(branch.to_owned())
        } else if crate::git_staging::is_hex_oid(head.trim()) {
            None
        } else {
            return None;
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let path_guard = destination::Destination::capture(&destination).ok()?;
        Some(Self {
            original,
            destination,
            common,
            read: caveats.fs_read.clone(),
            protected_branch,
            relocate_workspace_access: false,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            path_guard,
        })
    }
    pub(crate) fn matches_source(&self, cwd: &Path) -> bool {
        crate::git_staging::HeldRoots::bind(&self.read)
            .ok()
            .and_then(|held| crate::git_staging::discover_git_dirs(cwd, &held).ok())
            .is_some_and(|(common, _)| common == self.common)
    }
    pub(crate) fn ready(&self) -> Result<(), String> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.path_guard.check()?;
        Ok(())
    }

    pub(crate) fn cleanup_notice(&self) -> Option<String> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if self.path_guard.left_empty() {
            if self.path_guard.remove_empty().is_ok() {
                return None;
            }
            return Some(format!(
                "left empty directory {}; remove it if unwanted",
                task_path_literal(&self.destination)
            ));
        }
        None
    }

    pub(crate) fn verify(self) -> Option<AdoptedWorktree> {
        self.ready().ok()?;
        let held = crate::git_staging::HeldRoots::bind(&self.read).ok()?;
        let (common, admin) =
            crate::git_staging::discover_git_dirs(&self.destination, &held).ok()?;
        if common != self.common || admin == common || !admin.starts_with(common.join("worktrees"))
        {
            return None;
        }
        // Both directions must agree: the destination is a linked checkout,
        // and its registered admin entry points back at that very gitlink.
        let gitlink = self.destination.join(".git");
        if !gitlink.is_file() {
            return None;
        }
        let back = held.read_to_string(&admin, Path::new("gitdir")).ok()??;
        if resolved(Path::new(back.trim()))? != gitlink.canonicalize().ok()? {
            return None;
        }
        self.ready().ok()?;
        Some(AdoptedWorktree {
            original: self.original,
            worktree: self.destination,
            task_branch: crate::git_staging::read_head_branch(&admin, &held).ok(),
            common,
            admin,
            protected_branch: self.protected_branch,
            relocate_workspace_access: self.relocate_workspace_access,
        })
    }
}

#[cfg(test)]
#[path = "worktree_adoption_tests.rs"]
pub(crate) mod tests;
