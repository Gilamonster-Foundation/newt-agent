//! Fixed, one-shot publication of a session-owned PR. No model argv reaches gh.
use super::{ensure_net_granted, Caveats, Path, PermissionGate};
use crate::agentic::PublicationRefusal;
use crate::git_staging::{self as staging, MergeReceipt, Outcome};
use crate::worktree_adoption::WorktreeSession;
use crate::{ExecOutcome, TurnEndReason};
use newt_policy::permissions::{ChoiceSpec, HumanQuestionOutcome};
use serde_json::Value;

const SYNTAX: &str = "expected standalone gh pr merge <number> with no flags";
const UNOWNED: &str = "no mergeable PR receipt from this task";
const INVALID: &str = "forge returned incomplete or invalid pull request facts";
const PREFLIGHT: &str = "query($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,name:$name){nameWithOwner pullRequest(number:$number){id number title state isDraft isMergeQueueEnabled mergeable mergeStateStatus headRefOid commits(last:1){nodes{commit{oid statusCheckRollup{contexts(first:100){totalCount pageInfo{hasNextPage} nodes{__typename ... on CheckRun{status conclusion} ... on StatusContext{state}}}}}}}}}}";
const MERGE: &str = "mutation($id:ID!,$head:GitObjectID!){mergePullRequest(input:{pullRequestId:$id,mergeMethod:SQUASH,expectedHeadOid:$head}){pullRequest{id state mergeCommit{oid}}}}";

pub(in crate::agentic::tools) fn task_at<'a>(
    session: Option<&'a WorktreeSession>,
    workspace: &Path,
    cwd: &Path,
) -> Option<(&'a WorktreeSession, std::path::PathBuf)> {
    let session = session?;
    let task = session.task_root(workspace).ok()??;
    (cwd.canonicalize().ok()? == task).then_some((session, task))
}

pub(in crate::agentic::tools) async fn execute(
    source: &str,
    workspace: &Path,
    cwd: &Path,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    session: Option<&WorktreeSession>,
    observed: Option<&std::sync::OnceLock<Outcome>>,
) -> (String, ExecOutcome, Option<PublicationRefusal>) {
    let mut target = None;
    let run = async {
        let source = source.trim();
        let words: Vec<_> = source.split_ascii_whitespace().collect();
        let ["gh", "pr", "merge", number] = words.as_slice() else {
            return Err(SYNTAX);
        };
        if source.contains(['\r', '\n']) || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(SYNTAX);
        }
        let number = number
            .parse::<i32>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or(SYNTAX)?;
        #[cfg(test)]
        if let Ok(fixture) =
            MERGE_FIXTURE.try_with(|calls| calls.borrow_mut().next().expect("unexpected merge"))
        {
            assert_eq!(number, fixture.0);
            target = Some(("fixture".into(), "repo".into(), number, fixture.1.into()));
            return Err(tests::fixture_refusal(fixture).await);
        }
        let (session, task) = task_at(session, workspace, cwd).ok_or(UNOWNED)?;
        if !super::exec_granted(caveats, gate, "gh") {
            return Err("gh execution authority is required");
        }
        super::broker_available(caveats).map_err(|_| "governed gh staging is unavailable")?;
        let held = staging::HeldRoots::bind(&caveats.fs_read).map_err(|_| UNOWNED)?;
        let (common, _) = staging::discover_git_dirs(&task, &held).map_err(|_| UNOWNED)?;
        let remote = staging::literal_remote_url(&common, "origin", &held).map_err(|_| UNOWNED)?;
        let (owner, name) = crate::git_hardening::github_owner_repo(&remote).ok_or(UNOWNED)?;
        let url = format!("https://github.com/{owner}/{name}/pull/{number}");
        let head = session.merge_head(&task, &url).ok_or(UNOWNED)?;
        // This head comes from the owned PR and latest push receipts, not argv
        // or untrusted forge text. Failures before this point have no identity.
        target = Some((
            owner.to_ascii_lowercase(),
            name.to_ascii_lowercase(),
            number,
            head.clone(),
        ));
        for host in ["github.com", "api.github.com"] {
            ensure_net_granted(caveats, gate, host, "read and squash a session-owned PR")
                .map_err(|_| "operator did not grant GitHub network access")?;
        }
        let tools = staging::TrustContext::bind(&caveats.fs_write)
            .and_then(staging::TrustedTools::authenticate)
            .map_err(|_| "trusted gh staging is unavailable")?;
        let stage =
            super::publication_stage(&tools).map_err(|_| "trusted gh staging is unavailable")?;
        let pull = Pull {
            owner: &owner,
            name: &name,
            number,
            head: &head,
        };
        perform(
            pull,
            async |argv| {
                bounded_gh(&tools, stage.path(), argv)
                    .await
                    .map_err(|(reason, _)| reason)
            },
            |question| {
                gate.as_deref_mut()
                    .is_some_and(|gate| confirm(gate, &question))
            },
        )
        .await
    };
    match run.await {
        Ok(receipt) => {
            let outcome = Outcome::PrMerged(receipt);
            let text = outcome.to_string();
            if let Some(slot) = observed {
                let _ = slot.set(outcome);
            }
            (text, ExecOutcome::Passed, None)
        }
        Err(reason) => (
            format!("refused: {reason}"),
            ExecOutcome::Denied,
            target.and_then(|target| {
                PublicationRefusal::new(
                    "gh pr merge",
                    target,
                    reason,
                    TurnEndReason::RepeatedMergeRefusal,
                )
            }),
        ),
    }
}

#[cfg(test)]
type MergeFixture = (i32, &'static str, bool);

#[cfg(test)]
tokio::task_local! {
    pub(in crate::agentic) static MERGE_FIXTURE: std::cell::RefCell<std::array::IntoIter<MergeFixture, 2>>;
}

pub(super) fn confirm(gate: &mut dyn PermissionGate, question: &str) -> bool {
    use newt_interaction::SemanticRole;
    // Blank submission defaults to the first choice, never to approval.
    let options = [
        ChoiceSpec {
            id: "deny",
            label: "no — Deny (default)",
            key: "n",
            role: SemanticRole::Deny,
        },
        ChoiceSpec {
            id: "allow_once",
            label: "yes — Allow once",
            key: "y",
            role: SemanticRole::Allow,
        },
    ];
    matches!(gate.ask_choice(question, &options), HumanQuestionOutcome::Answer(id) if id == "allow_once")
}

struct Pull<'a> {
    owner: &'a str,
    name: &'a str,
    number: i32,
    head: &'a str,
}

fn argv(query: &str, variables: impl IntoIterator<Item = (&'static str, String)>) -> Vec<String> {
    let mut args = ["api", "graphql", "--hostname", "github.com", "-f"]
        .map(str::to_owned)
        .to_vec();
    args.push(format!("query={query}"));
    for (field, value) in variables {
        args.push(if field == "number" { "-F" } else { "-f" }.into());
        args.push(format!("{field}={value}"));
    }
    args
}

fn data(bytes: &[u8]) -> Option<Value> {
    let mut response: Value = serde_json::from_slice(bytes).ok()?;
    if response.get("errors").is_some() {
        return None;
    }
    Some(response.get_mut("data")?.take())
}

async fn perform(
    pull: Pull<'_>,
    mut run: impl AsyncFnMut(Vec<String>) -> Result<Vec<u8>, &'static str>,
    approve: impl FnOnce(String) -> bool,
) -> Result<MergeReceipt, &'static str> {
    let repo = format!("{}/{}", pull.owner, pull.name);
    let bytes = run(argv(
        PREFLIGHT,
        [
            ("owner", pull.owner.into()),
            ("name", pull.name.into()),
            ("number", pull.number.to_string()),
        ],
    ))
    .await?;
    let facts = data(&bytes).ok_or(INVALID)?;
    let remote_repo = &facts["repository"];
    let pr = &remote_repo["pullRequest"];
    if !remote_repo["nameWithOwner"]
        .as_str()
        .is_some_and(|name| name.eq_ignore_ascii_case(&repo))
        || pr["number"].as_i64() != Some(i64::from(pull.number))
    {
        return Err(INVALID);
    }
    match pr["isMergeQueueEnabled"].as_bool() {
        Some(true) => return Err("this repository uses a merge queue; the operator merges"),
        Some(false) => {}
        None => return Err(INVALID),
    }
    if pr["state"] != "OPEN" || pr["isDraft"].as_bool() != Some(false) {
        return Err("the pull request must be open and not a draft");
    }
    if pr["mergeable"] != "MERGEABLE" || pr["mergeStateStatus"] != "CLEAN" {
        return Err("GitHub does not report a clean, mergeable pull request");
    }
    let head = pr["headRefOid"]
        .as_str()
        .filter(|s| *s == pull.head)
        .ok_or("the pull request head does not match the revision this task pushed")?;
    let commits = pr
        .pointer("/commits/nodes")
        .and_then(Value::as_array)
        .ok_or(INVALID)?;
    let [commit] = commits.as_slice() else {
        return Err(INVALID);
    };
    if commit["commit"]["oid"] != head {
        return Err(INVALID);
    }
    let contexts = commit
        .pointer("/commit/statusCheckRollup/contexts")
        .ok_or(INVALID)?;
    let checks = contexts["nodes"].as_array().ok_or(INVALID)?;
    if checks.is_empty()
        || contexts["totalCount"].as_u64() != Some(checks.len() as u64)
        || contexts["pageInfo"]["hasNextPage"].as_bool() != Some(false)
        || !checks
            .iter()
            .all(|check| match check["__typename"].as_str() {
                Some("CheckRun") => {
                    check["status"] == "COMPLETED" && check["conclusion"] == "SUCCESS"
                }
                Some("StatusContext") => check["state"] == "SUCCESS",
                _ => false,
            })
    {
        return Err("all checks must be observed completed successfully");
    }
    let id = pr["id"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 256
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-+/=".contains(&b))
        })
        .ok_or(INVALID)?;
    let title = pr["title"].as_str().ok_or(INVALID)?;
    // JSON debug quoting keeps newlines/control characters out of the prompt.
    let title: String = title.chars().take(256).collect();
    let question = format!(
        "Squash merge {repo} #{} {title:?}\nHead: {head}\nChecks: {} successful (all completed)",
        pull.number,
        checks.len()
    );
    if !approve(question) {
        return Err("operator did not approve squash merge");
    }
    let result = run(argv(MERGE, [("id", id.into()), ("head", head.into())])).await?;
    let receipt = data(&result).ok_or("forge did not confirm the squash merge")?;
    let result = &receipt["mergePullRequest"]["pullRequest"];
    if result["id"] != id || result["state"] != "MERGED" {
        return Err("forge did not confirm the squash merge");
    }
    let oid = result["mergeCommit"]["oid"]
        .as_str()
        .ok_or("forge did not return a merge commit")?;
    MergeReceipt::validate(
        format!("https://github.com/{repo}/pull/{}", pull.number),
        head,
        oid,
    )
    .ok_or("forge did not return a valid merge commit")
}

pub(super) async fn bounded_gh(
    tools: &staging::TrustedTools,
    cwd: &Path,
    argv: Vec<String>,
) -> Result<Vec<u8>, (&'static str, ExecOutcome)> {
    use tokio::io::AsyncReadExt;
    const LIMIT: u64 = 256 * 1024;
    let mut command = tools
        .gh(argv)
        .map_err(|_| ("trusted gh is unavailable", ExecOutcome::Unavailable))?;
    command.current_dir(cwd).stderr(std::process::Stdio::null());
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let mut child = command
            .spawn()
            .map_err(|_| ("could not start trusted gh", ExecOutcome::Unavailable))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or(("missing forge response stream", ExecOutcome::Failed))?
            .take(LIMIT + 1);
        let mut bytes = Vec::new();
        stdout
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| ("could not read forge response", ExecOutcome::Failed))?;
        if bytes.len() as u64 > LIMIT {
            return Err(("forge response exceeds the size limit", ExecOutcome::Failed));
        }
        if !child.wait().await.is_ok_and(|status| status.success()) {
            return Err(("forge did not accept the request", ExecOutcome::Failed));
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| ("forge request deadline expired", ExecOutcome::TimedOut))?
}

#[cfg(test)]
#[path = "gh_merge_tests.rs"]
mod tests;
