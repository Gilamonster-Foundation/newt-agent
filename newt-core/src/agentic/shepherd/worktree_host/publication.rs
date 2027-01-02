//! A PR describes the committed range, including work from a resumed run.

use crate::agentic::shepherd::flock_workspace::git;
use crate::agentic::shepherd::Check;
use crate::worktree_adoption::ShepherdDraft;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

#[cfg(test)]
mod tests;

pub(super) type LandingChecks = HashMap<(String, String), Vec<Check>>;

pub(super) fn draft(
    repo: &Path,
    branch: &str,
    checks: &LandingChecks,
) -> anyhow::Result<ShepherdDraft> {
    let base = crate::git_hardening::origin_default_branch_name(repo)
        .ok_or_else(|| anyhow::anyhow!("origin has no recorded default branch"))?;
    let oid = git(
        repo,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    )?;
    let fork = git(
        repo,
        &["merge-base", &format!("refs/remotes/origin/{base}"), &oid],
    )?;
    let stat = git(
        repo,
        &[
            "-c",
            "core.quotePath=true",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--stat=100,70,40",
            &fork,
            &oid,
            "--",
        ],
    )?;
    anyhow::ensure!(!stat.is_empty(), "no changes against the default branch");
    let range = format!("{fork}..{oid}");
    let commits = git(
        repo,
        &[
            "log",
            "--reverse",
            "--max-count=40",
            "--format=%h %T %s",
            &range,
            "--",
        ],
    )?;
    let mut body = format!("## What this PR does\n\nCommitted changes in `{range}`\n\n");
    for line in stat.lines() {
        writeln!(body, "    {line}")?;
    }
    body.push_str("\nCommits (up to the latest 40)\n\n");
    let mut results = String::new();
    for row in commits.lines() {
        let mut fields = row.splitn(3, ' ');
        let (Some(commit), Some(tree)) = (fields.next(), fields.next()) else {
            continue;
        };
        let subject: String = fields
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(160)
            .collect();
        writeln!(body, "    {commit}  {subject}")?;
        if let Some(runs) = checks.get(&(commit.to_string(), tree.to_string())) {
            for run in runs {
                if let Some(code) = run.exit {
                    // Indented Markdown keeps command text literal, including backticks.
                    let command = run.command.replace(['\n', '\r'], " ");
                    writeln!(results, "    {commit}  exit {code}  {command}")?;
                }
            }
        }
    }
    body.push_str("\n## Test plan\n\n");
    if results.is_empty() {
        body.push_str("No acceptance check result was recorded for the listed commits.");
    } else {
        body.push_str(&results);
    }
    Ok(ShepherdDraft { base, oid, body })
}
