//! Pin a plan's selected repository and base before the operator approves it.
use std::path::{Path, PathBuf};

use crate::{git_hardening, git_staging, Caveats};
use newt_policy::caveats::permits_path;

use crate::agentic::shepherd::flock_workspace::git;

pub(super) fn plan_checkout(
    launch: &Path,
    cwd: &Path,
    selected: Option<&str>,
    base_ref: Option<&str>,
    prompt: &str,
    caveats: &Caveats,
) -> Result<(PathBuf, String), String> {
    let launch = launch.canonicalize().map_err(|e| e.to_string())?;
    let requested = selected.map_or_else(|| cwd.to_owned(), |s| launch.join(s));
    let locate = |path: &Path| -> Result<(PathBuf, PathBuf), String> {
        let path = path.canonicalize().map_err(|e| e.to_string())?;
        if !path.starts_with(&launch) {
            return Err("the selected checkout is outside the session workspace".into());
        }
        let (admin, common, repo) = git_hardening::scoped_repository_paths(&path, &caveats.fs_read)
            .map_err(|e| e.to_string())?;
        let repo = repo.ok_or("the selected repository has no worktree")?;
        let repo = if repo.starts_with(&launch) {
            repo
        } else if launch.starts_with(&repo) {
            // Keep scratch worktrees under the session when launched in a subdirectory.
            launch.clone()
        } else {
            return Err("the selected checkout is outside the session workspace".into());
        };
        if !permits_path(&caveats.fs_write, &repo.to_string_lossy()) {
            return Err("the repository root is outside the writable session workspace".into());
        }
        if [&admin, &common]
            .iter()
            .any(|dir| !permits_path(&caveats.fs_write, &dir.to_string_lossy()))
        {
            return Err(
                "the selected repository's Git directory is outside the write grant".into(),
            );
        }
        Ok((repo, common))
    };
    let mut pulls = crate::agentic::shepherd::flock_workspace::github_refs(prompt);
    pulls.retain(|(_, _, kind, _)| kind == "pull");
    pulls.sort();
    pulls.dedup();
    let (repo, revision) = match pulls.as_slice() {
        [] => (locate(&requested)?.0, base_ref.unwrap_or("HEAD").to_owned()),
        [(owner, name, _, number)] => {
            let slug = format!("{owner}/{name}");
            let held = git_staging::HeldRoots::bind(&caveats.fs_read).map_err(|e| e.to_string())?;
            let matches_origin = |path: &Path| {
                let (repo, common) = locate(path).ok()?;
                let remote = git_staging::literal_remote_url(&common, "origin", &held).ok()?;
                let (owner, name) = git_hardening::github_owner_repo(&remote)?;
                format!("{owner}/{name}")
                    .eq_ignore_ascii_case(&slug)
                    .then_some(repo)
            };
            let repo = matches_origin(&requested)
                .or_else(|| {
                    (selected.is_none() && Path::new(name).components().count() == 1)
                        .then(|| matches_origin(&launch.join(name)))
                        .flatten()
                })
                .ok_or_else(|| {
                    format!("Select the local checkout of {slug} with update_plan cwd.")
                })?;
            let pr_ref = format!("refs/pull/{number}/head");
            let revision = match base_ref {
                None => pr_ref,
                Some(oid) if git_staging::is_hex_oid(oid) => {
                    if git(&repo, &["rev-parse", "--verify", &pr_ref])
                        .is_ok_and(|fetched| !fetched.eq_ignore_ascii_case(oid)) {
                        return Err(format!("The proposed commit disagrees with the fetched head of {slug}#{number}. Refresh the PR ref before approving."));
                    }
                    oid.to_owned()
                },
                Some(_) => {
                    return Err(format!(
                        "Use the full headRefOid of {slug}#{number} as the plan's base_ref."
                    ))
                }
            };
            (repo, revision)
        }
        _ => match (selected, base_ref) {
            (Some(_), Some(rev)) => (locate(&requested)?.0, rev.to_owned()),
            _ => return Err("The request names several PRs. Specify the intended cwd and base_ref in update_plan.".into()),
        },
    };
    if revision != "HEAD"
        && !git_staging::is_hex_oid(&revision)
        && git(
            &repo,
            &["check-ref-format", &format!("refs/heads/{revision}")],
        )
        .is_err()
    {
        return Err("base_ref must be a commit ID or a Git ref name".into());
    }
    let commit = git(&repo, &["rev-parse", "--verify", "--end-of-options", &format!("{revision}^{{commit}}")])
        .map_err(|_| format!("The selected revision {revision:?} is unavailable in this checkout. Fetch the requested revision and set update_plan base_ref to its full commit ID."))?;
    Ok((repo, commit))
}

// The production host uses Unix held-root reads for the literal PR origin.
// Its kernel-fence preflight currently admits Linux and macOS.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::agentic::shepherd::flock_workspace::WorktreeWorkspace;

    /// Grounds the shepherd's mocked placement against independent repositories
    /// with distinct commits, plus a local PR ref behind the nested checkout.
    #[test]
    fn plan_checkout_pins_the_nested_repository_and_pr_head() {
        let temp = tempfile::tempdir().unwrap();
        let outer = temp.path().canonicalize().unwrap();
        let child = outer.join("widget");
        std::fs::create_dir(&child).unwrap();
        for (dir, message) in [(&outer, "outer"), (&child, "PR head")] {
            git(dir, &["init", "-q"]).unwrap();
            git(dir, &["config", "user.name", "Fixture"]).unwrap();
            git(dir, &["config", "user.email", "fixture@example.org"]).unwrap();
            git(dir, &["commit", "--allow-empty", "-qm", message]).unwrap();
        }
        git(
            &child,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/fixture/widget.git",
            ],
        )
        .unwrap();
        let pr_head = git(&child, &["rev-parse", "HEAD"]).unwrap();
        git(&child, &["update-ref", "refs/pull/17/head", &pr_head]).unwrap();
        git(&child, &["commit", "--allow-empty", "-qm", "later"]).unwrap();
        let access = crate::Scope::only([outer.to_string_lossy().into_owned()]);
        let grants = Caveats {
            fs_read: access.clone(),
            fs_write: access,
            ..Caveats::default()
        };
        let request = "Fix the pipelines on https://github.com/fixture/widget/pull/17";
        let resolve =
            |dir, rev, prompt: &str| plan_checkout(&outer, &outer, dir, rev, prompt, &grants);
        // The outer commit does not exist in the nested repository. A plan
        // that moves there without a revision starts at its own HEAD.
        let outer_head = git(&outer, &["rev-parse", "HEAD"]).unwrap();
        let why = resolve(Some("widget"), Some(&outer_head), "Run the tests").unwrap_err();
        assert!(why.contains("unavailable in this checkout"), "{why}");
        let (moved, head) = resolve(Some("widget"), None, "Run the tests").unwrap();
        assert_eq!(moved, child);
        assert_eq!(head, git(&child, &["rev-parse", "HEAD"]).unwrap());
        let (repo, base) = resolve(None, None, request).unwrap();
        assert_eq!(repo, child);
        assert_eq!(base, pr_head);
        let member =
            WorktreeWorkspace::create(dunce::simplified(&repo), "placement", &base).unwrap();
        assert_eq!(git(member.path(), &["rev-parse", "HEAD"]).unwrap(), pr_head);
        let session = crate::worktree_adoption::WorktreeSession::default();
        session.record_shepherd_worktree(member.path(), "task", &repo);
        assert_eq!(
            session.task_root(&outer).unwrap().as_deref(),
            Some(member.path().canonicalize().unwrap().as_path())
        );
        let subdir = child.join("src");
        std::fs::create_dir(&subdir).unwrap();
        assert_eq!(
            plan_checkout(
                &subdir,
                &subdir,
                None,
                Some(&pr_head),
                "Inspect CI",
                &grants
            )
            .unwrap(),
            (subdir, pr_head.clone())
        );
        let denied = Caveats {
            fs_write: crate::Scope::none(),
            ..grants.clone()
        };
        assert!(
            plan_checkout(&outer, &outer, Some("widget"), None, "Inspect CI", &denied).is_err()
        );
        assert!(plan_checkout(&child, &child, Some(".."), None, "Inspect CI", &grants).is_err());
        let child_head = git(&child, &["rev-parse", "HEAD"]).unwrap();
        assert!(resolve(Some("."), None, request).is_err());
        assert!(resolve(None, Some(&child_head), request).is_err());
        let unfamiliar = request.replace("/17", "/18");
        assert!(resolve(None, None, &unfamiliar).is_err());
        assert_eq!(
            resolve(None, Some(&pr_head), &unfamiliar).unwrap().1,
            pr_head
        );
        assert_eq!(
            resolve(Some("widget"), Some(&pr_head), "Fix the widget branch").unwrap(),
            (repo, pr_head)
        );
    }
}
