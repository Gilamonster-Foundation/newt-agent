//! Script the transport below the parser and approval boundary. No live writes.
use super::*;
use newt_policy::permissions::{
    ChoiceSpec, HumanQuestionOutcome, PermissionDecision, PermissionRequest,
};
use serde_json::json;
use std::collections::VecDeque;

const CMD: &str = "gh issue edit 7 11 19 --milestone 'Release 9' 2>&1";
const REPO: &str = "Owner/Repo";

fn milestone(number: u64, title: &str) -> Value {
    json!({"number":number, "id": number + 500, "title":title, "state":"open",
        "html_url": format!("https://github.com/{REPO}/milestone/{number}")})
}
fn target() -> Value {
    milestone(4, "Release 9")
}
fn issue(number: u64, milestone: Value) -> Value {
    json!({"number":number, "id": number + 1000, "milestone":milestone, "state":"closed",
        "html_url":format!("https://github.com/{REPO}/issues/{number}")})
}

#[test]
fn edits_accept_only_one_explicit_batch_and_no_other_fields() {
    let draft = Draft::parse("gh issue edit -R=Owner/Repo 11 -m 'Release 9' 19 2>&1").unwrap();
    assert_eq!(draft.issues, [11, 19]);
    assert_eq!(draft.title, "Release 9");
    let wrapped =
        Draft::parse("gh issue edit 7 \\\n  11 19 \\\n  --milestone 'Release 9' 2>&1").unwrap();
    assert_eq!(wrapped.issues, [7, 11, 19]);
    assert_eq!(wrapped.title, "Release 9");
    assert!(repository("https://github.com/Other/Repo", draft.repo.as_deref()).is_err());
    for args in [
        "--milestone v1",
        "0 -m v1",
        "1 01 -m v1",
        "1 1 -m v1",
        "1 2-9 -m v1",
        "1 -m ''",
        "1 -m v1 -m v2",
        "1 --repo owner/repo -R a/b -m v1",
        "1 -m -R a/b",
        "1 -m 'v1\n forged'",
        "1 -m 'v1 \\\n forged'",
        "1 \\\n >file 2 -m v1",
        "1 \\\n 2 -m v1; echo done",
        "1 \\\n $(echo 2) -m v1",
        "1 \\\n 2 -m v1 | head -1",
        "1 -m v1 --add-label demo",
        "1 --remove-milestone",
        "1 -m v1 > file",
        "1 -m v1; echo ok",
        "1 -m $TITLE",
    ] {
        assert!(
            Draft::parse(&format!("gh issue edit {args}")).is_err(),
            "{args}"
        );
    }
    let many = (1..=101)
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(Draft::parse(&format!("gh issue edit {many} -m r")).is_err());
}

struct Review {
    answer: HumanQuestionOutcome,
    prompts: Vec<String>,
}

impl PermissionGate for Review {
    fn ask_dependency_fetch(&mut self, _: &Caveats, _: &PermissionRequest) -> PermissionDecision {
        panic!("unexpected dependency fetch")
    }

    fn ask(&mut self, _: &[PermissionRequest]) -> PermissionDecision {
        panic!("ordinary tool access cannot approve a batch")
    }

    fn ask_question(&mut self, _: &str) -> HumanQuestionOutcome {
        panic!("the approval needs a named choice")
    }

    fn ask_choice(&mut self, question: &str, choices: &[ChoiceSpec]) -> HumanQuestionOutcome {
        assert_eq!(
            choices.iter().map(|c| c.id).collect::<Vec<_>>(),
            ["allow_once", "deny"]
        );
        self.prompts.push(question.to_owned());
        self.answer.clone()
    }
}

struct Trace {
    review: Vec<String>,
    writes: Vec<String>,
    requests: Vec<String>,
    report: String,
    result: Result<(), Failure>,
}

async fn approve(replies: Vec<Value>) -> Trace {
    run_with_answer(HumanQuestionOutcome::Answer("allow_once".into()), replies).await
}

async fn run_with_answer(answer: HumanQuestionOutcome, replies: Vec<Value>) -> Trace {
    let mut replies = VecDeque::from(replies);
    let mut review = Review {
        answer,
        prompts: vec![],
    };
    let (mut writes, mut report) = (vec![], String::new());
    let client = issue_client().unwrap();
    let mut requests = vec![];
    let mut forge = Forge {
        repo: REPO,
        client: &client,
        send: async |request: Request| {
            let url = request.url();
            assert_eq!(url.scheme(), "https");
            assert_eq!(url.host_str(), Some("api.github.com"));
            let path = url.path().strip_prefix("/repos/Owner/Repo/").unwrap();
            requests.push(format!("{} {path}", request.method()));
            match *request.method() {
                Method::GET => {
                    assert!(request.body().is_none());
                    if path == "milestones" {
                        assert!(url
                            .query()
                            .unwrap()
                            .starts_with("state=open&per_page=100&page="));
                    }
                }
                Method::PATCH => {
                    assert!(url.query().is_none());
                    let body: Value =
                        serde_json::from_slice(request.body().unwrap().as_bytes().unwrap())
                            .unwrap();
                    assert_eq!(body, json!({"milestone":4}));
                    writes.push(path.to_string());
                }
                _ => panic!("unexpected method"),
            }
            let value = replies.pop_front().expect("unexpected additional request");
            if value.is_null() {
                Err(("deadline expired", ExecOutcome::TimedOut))
            } else {
                Ok(serde_json::to_vec(&value).unwrap())
            }
        },
    };
    let result = forge
        .apply(
            Draft::parse(CMD).unwrap(),
            |question| gh_merge::confirm(&mut review, question),
            &mut report,
        )
        .await;
    assert!(replies.is_empty(), "unused script entries: {replies:?}");
    Trace {
        review: review.prompts,
        writes,
        requests,
        report,
        result,
    }
}

fn initial() -> Vec<Value> {
    vec![
        json!([target()]),
        issue(7, milestone(5, "Release 10")),
        issue(11, Value::Null),
        issue(19, target()),
    ]
}

#[tokio::test]
async fn one_review_shows_all_transitions_including_moves_and_skips_unchanged() {
    let mut script = initial();
    script.extend([
        target(),
        script[1].clone(),
        script[2].clone(),
        script[3].clone(),
        issue(7, target()),
        issue(7, target()),
        target(),
        script[2].clone(),
        issue(11, target()),
        issue(11, target()),
    ]);
    let trace = approve(script).await;
    assert_eq!(trace.result, Ok(()));
    assert_eq!(trace.review.len(), 1);
    let review = &trace.review[0];
    assert!(review.starts_with("Change issue milestones in Owner/Repo?"));
    assert!(review.contains("(3 listed, 2 to change)"));
    assert!(review.contains("#7    \"Release 10\" (#5) -> \"Release 9\" (#4)"));
    assert!(review.contains("#11    none -> \"Release 9\" (#4)"));
    assert!(review.contains("#19    \"Release 9\" (#4) -> \"Release 9\" (#4) (unchanged)"));
    assert_eq!(trace.writes, ["issues/7", "issues/11"]);
    assert!(trace.report.contains("#19 unchanged"));
    assert_eq!(
        trace.requests,
        [
            "GET milestones",
            "GET issues/7",
            "GET issues/11",
            "GET issues/19",
            "GET milestones/4",
            "GET issues/7",
            "GET issues/11",
            "GET issues/19",
            "PATCH issues/7",
            "GET issues/7",
            "GET milestones/4",
            "GET issues/11",
            "PATCH issues/11",
            "GET issues/11",
        ]
    );
}

#[tokio::test]
async fn decline_and_already_current_batches_never_write() {
    for answer in [
        HumanQuestionOutcome::Cancelled,
        HumanQuestionOutcome::ExitRequested,
        HumanQuestionOutcome::Unavailable,
        HumanQuestionOutcome::InputClosed,
        HumanQuestionOutcome::Answer("deny".into()),
        HumanQuestionOutcome::Answer("yes".into()),
    ] {
        let trace = run_with_answer(answer, initial()).await;
        assert_eq!(trace.review.len(), 1);
        assert_eq!(trace.result.unwrap_err().1, ExecOutcome::Denied);
        assert!(trace.writes.is_empty());
    }
    let trace = approve(vec![
        json!([target()]),
        issue(7, target()),
        issue(11, target()),
        issue(19, target()),
    ])
    .await;
    assert_eq!(trace.result, Ok(()));
    assert!(trace.review.is_empty() && trace.writes.is_empty());
}

#[tokio::test]
async fn missing_ambiguous_or_unbound_data_cannot_reach_approval() {
    for list in [
        json!([]),
        json!([target(), target()]),
        json!([milestone(2, "other")]),
    ] {
        let trace = approve(vec![list]).await;
        assert!(trace.result.is_err() && trace.review.is_empty() && trace.writes.is_empty());
    }
    let mut pr = issue(7, Value::Null);
    pr["pull_request"] = json!({});
    let mut other = issue(7, Value::Null);
    other["html_url"] = json!("https://github.com/Other/Repo/issues/7");
    let mut missing = issue(7, Value::Null);
    missing.as_object_mut().unwrap().remove("milestone");
    for response in [pr, other, missing, issue(11, target()), issue(7, json!({}))] {
        let trace = approve(vec![json!([target()]), response]).await;
        assert!(trace.result.is_err() && trace.review.is_empty() && trace.writes.is_empty());
    }
}

#[tokio::test]
async fn a_stale_preview_stops_before_any_patch() {
    let mut replaced = initial()[1].clone();
    replaced["id"] = json!(9999);
    let mut new_target = target();
    new_target["id"] = json!(9999);
    for extra in [
        vec![new_target],
        vec![target(), replaced],
        vec![
            target(),
            initial()[1].clone(),
            initial()[2].clone(),
            issue(19, Value::Null),
        ],
        vec![milestone(4, "renamed")],
        vec![
            target(),
            initial()[1].clone(),
            issue(11, milestone(7, "new")),
        ],
    ] {
        let mut script = initial();
        script.extend(extra);
        let trace = approve(script).await;
        assert_eq!(trace.result, Err(STALE));
        assert_eq!(trace.review.len(), 1);
        assert!(trace.writes.is_empty());
    }
}

#[tokio::test]
async fn unconfirmed_writes_stop_and_report_all_three_outcomes() {
    let mut replaced = issue(11, target());
    replaced["id"] = json!(7777);
    for bad in [
        Value::Null,
        issue(11, Value::Null),
        issue(19, target()),
        replaced,
    ] {
        let mut script = initial();
        script[3] = issue(19, Value::Null);
        script.extend([
            target(),
            script[1].clone(),
            script[2].clone(),
            script[3].clone(),
            issue(7, target()),
            issue(7, target()),
            target(),
            script[2].clone(),
            issue(11, target()),
            bad,
        ]);
        let trace = approve(script).await;
        assert!(trace.result.is_err());
        assert_eq!(trace.writes, ["issues/7", "issues/11"]);
        for line in ["#7 assigned", "#11 unconfirmed", "#19 not attempted"] {
            assert!(trace.report.contains(line), "{}", trace.report);
        }
    }
}

/// #3862: an earlier change must never authorize a later stale assignment.
#[tokio::test]
async fn stop_after_one_verified_write_if_the_next_assignment_or_target_changes() {
    for drift in [
        vec![milestone(4, "renamed")],
        vec![target(), issue(11, milestone(8, "Elsewhere"))],
        vec![target(), Value::Null],
    ] {
        let mut script = initial();
        script.extend([
            target(),
            script[1].clone(),
            script[2].clone(),
            script[3].clone(),
            issue(7, target()),
            issue(7, target()),
        ]);
        script.extend(drift);
        let trace = approve(script).await;
        assert!(trace.result.is_err());
        assert_eq!(trace.writes, ["issues/7"]);
        assert!(trace.report.contains("#7 assigned"));
        assert!(trace.report.contains("#11 not attempted"));
    }
}

/// #3862: a lost PATCH result must trigger a GET, never another write.
#[tokio::test]
async fn a_lost_write_result_is_reported_from_an_independent_read() {
    for (checked, label) in [
        (issue(7, target()), "#7 verified by readback only"),
        (issue(7, Value::Null), "#7 unconfirmed"),
        (Value::Null, "#7 unconfirmed"),
    ] {
        let mut script = initial();
        script.extend([
            target(),
            script[1].clone(),
            script[2].clone(),
            script[3].clone(),
            Value::Null,
            checked,
        ]);
        let trace = approve(script).await;
        assert!(trace.result.is_err());
        assert_eq!(trace.writes, ["issues/7"]);
        assert!(trace.report.contains(label), "{}", trace.report);
        assert_eq!(trace.requests.last().unwrap(), "GET issues/7");
        assert!(trace.report.contains("#11 not attempted"));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 07:28 EST | Date: 2026-12-26
