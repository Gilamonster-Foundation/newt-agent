use super::*;
use serde_json::{json, Value};
use std::cell::RefCell;

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MERGED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const URL: &str = "https://github.com/fixture/repo/pull/7";

fn facts() -> Value {
    json!({"data":{"repository":{"nameWithOwner":"fixture/repo","pullRequest":{
        "id":"PR_fixture","number":7,"state":"OPEN","isDraft":false,
        "isMergeQueueEnabled":false,"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN",
        "headRefOid":HEAD,"title":"Fixture",
        "commits":{"nodes":[{"commit":{"oid":HEAD,"statusCheckRollup":{"contexts":{
            "totalCount":2,"pageInfo":{"hasNextPage":false},"nodes":[
                {"__typename":"CheckRun","status":"COMPLETED","conclusion":"SUCCESS"},
                {"__typename":"StatusContext","state":"SUCCESS"}
            ]
        }}}}]}
    }}}})
}

pub(super) async fn fixture_refusal((number, head, clean): MergeFixture) -> &'static str {
    let mut facts = facts();
    let pr = &mut facts["data"]["repository"]["pullRequest"];
    pr["number"] = number.into();
    pr["headRefOid"] = head.into();
    pr["commits"]["nodes"][0]["commit"]["oid"] = head.into();
    if !clean {
        pr["mergeStateStatus"] = "BLOCKED".into();
    }
    let bytes = serde_json::to_vec(&facts).unwrap();
    perform(
        Pull {
            owner: "fixture",
            name: "repo",
            number,
            head,
        },
        async |argv| {
            assert!(argv.iter().any(|arg| arg == &format!("query={PREFLIGHT}")));
            Ok(bytes.clone())
        },
        |_| false,
    )
    .await
    .unwrap_err()
}

fn mutation_result() -> Value {
    json!({"data":{"mergePullRequest":{"pullRequest":{
        "id":"PR_fixture","state":"MERGED","mergeCommit":{"oid":MERGED}
    }}}})
}

async fn simulate(
    preflight: Value,
    mutation: Value,
    allow: bool,
) -> (
    Result<MergeReceipt, &'static str>,
    Vec<Vec<String>>,
    Vec<String>,
) {
    let invocations = RefCell::new(Vec::new());
    let mut prompts = Vec::new();
    let pull = Pull {
        owner: "fixture",
        name: "repo",
        number: 7,
        head: HEAD,
    };
    let outcome = perform(
        pull,
        async |argv| {
            let mut invocations = invocations.borrow_mut();
            let value = if invocations.is_empty() {
                &preflight
            } else {
                &mutation
            };
            invocations.push(argv);
            Ok(serde_json::to_vec(value).unwrap())
        },
        |question| {
            prompts.push(question);
            allow
        },
    )
    .await;
    (outcome, invocations.into_inner(), prompts)
}

/// #3377: forge refusals use exactly one fixed read invocation; none may
/// show an approval prompt or invoke the mutation. Denial prompts once.
#[tokio::test]
async fn gh_merge_preflight_refuses_without_mutation() {
    let pr = "/data/repository/pullRequest";
    let contexts = format!("{pr}/commits/nodes/0/commit/statusCheckRollup/contexts");
    for (field, value) in [
        (format!("{pr}/number"), json!(8)),
        (format!("{pr}/state"), json!("CLOSED")),
        (format!("{pr}/isDraft"), json!(true)),
        (format!("{pr}/isMergeQueueEnabled"), json!(true)),
        (format!("{pr}/mergeable"), json!("CONFLICTING")),
        (format!("{pr}/mergeStateStatus"), json!("BLOCKED")),
        (format!("{pr}/headRefOid"), json!(MERGED)),
        (format!("{contexts}/nodes/0/status"), json!("IN_PROGRESS")),
        (format!("{contexts}/nodes/0/conclusion"), json!("FAILURE")),
        (format!("{contexts}/nodes/1/state"), json!("PENDING")),
        (format!("{contexts}/pageInfo/hasNextPage"), json!(true)),
        (format!("{contexts}/totalCount"), json!(3)),
    ] {
        let mut preflight = facts();
        *preflight.pointer_mut(&field).unwrap() = value;
        let (outcome, invocations, prompts) = simulate(preflight, mutation_result(), true).await;
        assert!(outcome.is_err(), "{field}: {outcome:?}");
        assert_eq!(invocations.len(), 1, "{field}");
        assert!(prompts.is_empty(), "{field}");
    }
    let (outcome, invocations, prompts) = simulate(facts(), mutation_result(), false).await;
    assert!(outcome.is_err());
    assert_eq!(invocations.len(), 1);
    assert_eq!(prompts.len(), 1);
}

/// #3377: approval binds the observed facts and the mutation returns a
/// receipt only when the structured response names the landed commit.
#[tokio::test]
async fn gh_merge_approved_mutation_has_a_fixed_shape_and_validated_receipt() {
    let (outcome, invocations, prompts) = simulate(facts(), mutation_result(), true).await;
    assert_eq!(invocations.len(), 2);
    assert_eq!(invocations[1], [
        "api", "graphql", "--hostname", "github.com", "-f",
        "query=mutation($id:ID!,$head:GitObjectID!){mergePullRequest(input:{pullRequestId:$id,mergeMethod:SQUASH,expectedHeadOid:$head}){pullRequest{id state mergeCommit{oid}}}}",
        "-f", "id=PR_fixture", "-f", &format!("head={HEAD}"),
    ]);
    assert_eq!(prompts.len(), 1);
    for fact in ["fixture/repo", "#7", "Fixture", HEAD, "2 successful"] {
        assert!(prompts[0].contains(fact));
    }
    let outcome = outcome.unwrap();
    assert_eq!(outcome.url(), URL);
    assert_eq!(outcome.oid(), MERGED);
    for value in [json!("merged!"), json!({"errors":[{}]}), json!({"data":{}})] {
        let (outcome, invocations, _) = simulate(facts(), value, true).await;
        assert_eq!(invocations.len(), 2);
        assert!(outcome.is_err());
    }
}

/// #3370: the harness makes the task worktree for what a shepherd run landed
/// and records it with the same call a model-made worktree gets. Before it is
/// recorded the brokers' predicate finds no task ("no mergeable PR receipt
/// from this task"); after, it accepts the worktree and nothing else.
#[test]
fn a_harness_recorded_task_worktree_is_the_one_the_brokers_accept() {
    use crate::worktree_adoption::tests::{fixture, link};
    let (temp, policy, _) = fixture(false);
    link(&policy);
    let session = WorktreeSession::default();
    let original = &temp.path().join("main").canonicalize().unwrap();
    let task = &policy.worktree;
    assert!(task_at(Some(&session), original, task).is_none());

    session.record_task_worktree(task, "shepherd/all");

    let (_, found) = task_at(Some(&session), original, task).expect("the recorded worktree");
    assert_eq!(&found, task);
    assert!(
        task_at(Some(&session), original, original).is_none(),
        "the original checkout is not the task"
    );
}
