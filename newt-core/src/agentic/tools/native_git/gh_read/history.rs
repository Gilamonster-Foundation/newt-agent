//! A branch name can outlive a merged PR. Add local, typed context to the
//! decision when the session already holds the complete read authority.
use super::super::GovernedPushPlan;
use super::{arguments, run_staged_read, Caveats, Duration};
use newt_policy::caveats::CaveatsExt;

const UNKNOWN: &str = "PR history unavailable. Check for an earlier merge before pushing.";

pub(in crate::agentic::tools::native_git) async fn push_context(
    plan: &GovernedPushPlan,
    caps: &Caveats,
) -> String {
    let hosts = ["github.com", "api.github.com"];
    // This advisory lookup never asks for permissions and cannot run under
    // a grant for Git transport alone.
    if !hosts.iter().all(|host| caps.permits_net(host))
        || !crate::git_hardening::exec_held(caps, "gh")
    {
        return "PR history not checked. A missing branch may already be merged.".into();
    }
    let repo = format!("github.com/{}/{}", plan.owner, plan.name);
    let request = [
        "gh",
        "pr",
        "list",
        "--head",
        &plan.branch,
        "--state",
        "all",
        "--limit",
        "10",
        "--json",
        "number,state,headRefName,headRefOid,isCrossRepository",
        "--repo",
        &repo,
    ]
    .map(str::to_owned);
    let Ok((mut argv, Some(repo), false)) = arguments(&request) else {
        return UNKNOWN.into();
    };
    argv.extend(["--repo".into(), repo]);
    let approved = hosts.map(str::to_owned);
    let lookup = run_staged_read(&argv, hosts[0], &approved, caps);
    match tokio::time::timeout(Duration::from_secs(5), lookup).await {
        Ok(Ok(read)) if read.code == Some(0) => describe(&read.stdout, &plan.branch, &plan.oid),
        _ => UNKNOWN.into(),
    }
}

/// Never put titles, free text or diagnostics from GitHub in the choice.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pull {
    number: u64,
    state: State,
    head_ref_name: String,
    head_ref_oid: String,
    is_cross_repository: bool,
}

#[derive(serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
enum State {
    Open,
    Merged,
    Closed,
}

fn describe(json: &str, branch: &str, oid: &str) -> String {
    let Ok(mut pulls) = serde_json::from_str::<Vec<Pull>>(json) else {
        return UNKNOWN.into();
    };
    pulls.retain(|pr| !pr.is_cross_repository && pr.head_ref_name == branch);
    if pulls
        .iter()
        .any(|pr| pr.number == 0 || !crate::git_staging::is_hex_oid(&pr.head_ref_oid))
    {
        return UNKNOWN.into();
    }
    if pulls.is_empty() {
        return "No matching PR in the latest 10 results for this branch.".into();
    }
    let mut notes = Vec::new();
    for state in [State::Open, State::Merged, State::Closed] {
        let Some(pr) = pulls
            .iter()
            .filter(|p| p.state == state)
            .min_by_key(|p| p.head_ref_oid != oid)
        else {
            continue;
        };
        let status = match state {
            State::Open => "open",
            State::Merged => "merged",
            State::Closed => "closed",
        };
        let head = if pr.head_ref_oid == oid {
            "same commit"
        } else {
            "different commit"
        };
        notes.push(format!("PR #{} {status} ({head})", pr.number));
    }
    let mut summary = notes.join(" · ");
    if pulls.iter().any(|pr| pr.state == State::Merged) {
        summary.push_str("\n    Pushing can recreate a branch deleted after merge.");
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn push_preview_distinguishes_reuse_and_skips_fork_matches() {
        let oid = "a".repeat(40);
        let row = |n, state: &str, sha: &str, fork: bool| {
            serde_json::json!({
                "number":n,"state":state,"headRefName":"task","headRefOid":sha,"isCrossRepository":fork,
                "title":"this must not reach the decision"
            })
        };
        let other = "b".repeat(40);
        let pulls = serde_json::json!([
            row(1, "MERGED", &oid, true),
            row(2, "OPEN", &oid, false),
            row(3, "MERGED", &other, false),
            row(4, "CLOSED", &other, false)
        ]);
        let summary = describe(&pulls.to_string(), "task", &oid);
        assert!(
            summary.contains("#2 open (same commit)")
                && summary.contains("#3 merged (different commit)")
        );
        assert!(summary.contains("#4 closed") && summary.contains("recreate"));
        assert!(!summary.contains("#1") && !summary.contains("this must not"));
        assert!(describe(&pulls.to_string(), "different", &oid).contains("No matching"));
        for bad in ["diagnostic", "null", r#"[{"number":-1}]"#] {
            assert_eq!(describe(bad, "task", &oid), UNKNOWN);
        }
    }
}
