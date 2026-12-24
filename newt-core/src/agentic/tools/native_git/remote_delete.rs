//! A remote delete is a separate, interactive operation. The only permitted
//! target is origin's copy of this checkout, at the exact checked-out commit.
//! Its receipt revokes push evidence and never authorizes another operation.
use super::{
    gh_merge, publication_declined, publication_stage, GovernedCommand, GovernedPush,
    GovernedPushPlan, PermissionGate,
};
use crate::git_staging::{is_hex_oid, validate_branch_name, StagingRepo};
use crate::ExecOutcome;

pub(super) const USAGE: &str = "To request deletion, use the worktree as cwd and run only `git push origin --delete <checked-out-branch>`. An operator must approve this deletion once.";

fn flag(word: &str) -> bool {
    matches!(word, "--delete" | "-d")
}

/// Pick safe help for a rejected compound command. This has no role in
/// authorizing the operation. Never recommend republishing a rejected delete.
pub(super) fn retry(source: &str) -> &'static str {
    if crate::shell_inspect::inspect_shell(source).is_ok_and(|inspection| {
        inspection
            .commands
            .iter()
            .flat_map(|c| &c.argv)
            .any(|word| {
                super::literal(word).is_some_and(|arg| {
                    flag(&arg) || arg.starts_with("--delete=") || arg.starts_with(':')
                })
            })
    }) {
        USAGE
    } else {
        super::PUSH_RETRY
    }
}

pub(super) fn parse(args: &[String]) -> Result<Option<GovernedPush>, String> {
    if !args.iter().any(|word| flag(word)) {
        return Ok(None);
    }
    let [a, b, branch] = args else {
        return Err("refused: a remote deletion needs exactly one branch on origin".into());
    };
    if !((flag(a) && b == "origin") || (a == "origin" && flag(b)))
        || branch.starts_with(['-', '+'])
        || branch.starts_with("refs/")
        || branch == "HEAD"
        || validate_branch_name(branch).is_err()
    {
        return Err(
            "refused: a remote deletion needs a literal short branch name on origin".into(),
        );
    }
    Ok(Some(GovernedPush {
        delete: true,
        dry_run: false,
        remote: "origin".into(),
        requested_branch: Some(branch.clone()),
    }))
}

/// Git's pre-push protocol describes the absent local source with the
/// deletion marker and a zero ID. The remote ID must match before publication.
pub(super) fn hook_input(plan: &GovernedPushPlan) -> String {
    format!(
        "(delete) {} refs/heads/{} {}\n",
        "0".repeat(plan.oid.len()),
        plan.branch,
        plan.oid
    )
}

const UNVERIFIED: &str = "could not verify the remote branch and default branch";
const PROTECTED: &str = "deleting the remote default branch is prohibited";
const MOVED: &str = "the remote tip differs from the checked-out commit. Review the branch before requesting deletion";

fn inspect_listing(listing: &str, branch: &str, oid: &str) -> Result<bool, &'static str> {
    let target = format!("refs/heads/{branch}");
    let mut default = None;
    let mut present = false;
    for line in listing.lines() {
        let (value, name) = line.split_once('\t').ok_or(UNVERIFIED)?;
        if name == "HEAD" {
            if let Some(head) = value.strip_prefix("ref: refs/heads/") {
                if default.replace(head).is_some() || validate_branch_name(head).is_err() {
                    return Err(UNVERIFIED);
                }
            } else if !is_hex_oid(value) {
                return Err(UNVERIFIED);
            }
        } else if name == target {
            if !is_hex_oid(value) || present {
                return Err(UNVERIFIED);
            }
            if value != oid {
                return Err(MOVED);
            }
            present = true;
        }
    }
    match default {
        None => Err(UNVERIFIED),
        Some(head) if head == branch => Err(PROTECTED),
        Some(_) => Ok(present),
    }
}

fn present(plan: &GovernedPushPlan, stage: &StagingRepo) -> Result<bool, &'static str> {
    let output = plan
        .tools
        .git([
            "-c",
            "http.followRedirects=false",
            "ls-remote",
            "--symref",
            &plan.url,
            "HEAD",
            &format!("refs/heads/{}", plan.branch),
        ])
        .current_dir(stage.path())
        .output()
        .map_err(|_| UNVERIFIED)?;
    if !output.status.success() {
        return Err(UNVERIFIED);
    }
    inspect_listing(
        std::str::from_utf8(&output.stdout).map_err(|_| UNVERIFIED)?,
        &plan.branch,
        &plan.oid,
    )
}

pub(super) fn execute(
    command: &GovernedCommand,
    plan: &GovernedPushPlan,
    gate: &mut Option<&mut dyn PermissionGate>,
    observed: Option<&std::sync::OnceLock<crate::git_staging::Outcome>>,
) -> (String, ExecOutcome) {
    let deny = |reason| {
        (
            command.render(
                format!("refused: {reason}. No remote deletion was attempted."),
                false,
            ),
            ExecOutcome::Denied,
        )
    };
    let Some(operator) = gate
        .as_deref_mut()
        .filter(|g| g.requires_publication_review())
    else {
        return deny("remote branch deletion requires an interactive operator");
    };
    let Ok(stage) = publication_stage(&plan.tools) else {
        return deny("trusted staging checks failed");
    };
    match present(plan, &stage) {
        Err(reason) => return deny(reason),
        Ok(false) => return deny("the remote branch is already absent"),
        Ok(true) => {}
    }
    let target = format!("refs/heads/{}", plan.branch);
    let question = format!(
        "Delete this remote branch from github.com/{}/{}?\n\n    Remote  origin\n    Branch  {target:?}\n    Commit  {}\n\nThe local branch and worktree will stay. This removes the branch from GitHub for everyone.",
        plan.owner, plan.name, plan.oid,
    );
    if !gh_merge::confirm(operator, &question) {
        return publication_declined(command, "the remote branch deletion");
    }
    // The server enforces the observed tip even if the ref changes while
    // the operator reads the prompt. Never accept a lease from the caller.
    let lease = format!("--force-with-lease={target}:{}", plan.oid);
    let result = plan
        .tools
        .git([
            "-c",
            "http.followRedirects=false",
            "push",
            "--porcelain",
            &lease,
            &plan.url,
            &format!(":{target}"),
        ])
        .current_dir(stage.path())
        .output();
    if !result.is_ok_and(|output| output.status.success()) || present(plan, &stage) != Ok(false) {
        return (command.render("failed: remote deletion could not be confirmed. Check the remote branch before any retry.".into(), false), ExecOutcome::Failed);
    }
    let receipt = crate::git_staging::Outcome::RemoteDeleted {
        oid: plan.oid.clone(),
        owner: plan.owner.clone(),
        name: plan.name.clone(),
        branch: plan.branch.clone(),
    };
    let text = command.render(receipt.to_string(), true);
    if let Some(slot) = observed {
        let _ = slot.set(receipt);
    }
    (text, ExecOutcome::Passed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_verified_nondefault_remote_tip_can_be_deleted() {
        let oid = "a".repeat(40);
        let head = "ref: refs/heads/trunk\tHEAD\n";
        let branch = format!("{oid}\trefs/heads/topic\n");
        let listing = format!("{head}{oid}\tHEAD\n{branch}");
        assert_eq!(inspect_listing(&listing, "topic", &oid), Ok(true));
        assert_eq!(inspect_listing(head, "topic", &oid), Ok(false));
        assert_eq!(inspect_listing(&listing, "trunk", &oid), Err(PROTECTED));
        assert_eq!(
            inspect_listing(&listing, "topic", &"b".repeat(40)),
            Err(MOVED)
        );
        for bad in [
            branch.clone(),
            format!("{listing}{branch}"),
            format!("{listing}{head}"),
            "junk".into(),
        ] {
            assert_eq!(inspect_listing(&bad, "topic", &oid), Err(UNVERIFIED));
        }
    }
}
