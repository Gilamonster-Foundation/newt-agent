use super::{dispatch_with_operator, real_git_output, Caveats, Operator, Path, WorktreeSession};
use std::os::unix::fs::PermissionsExt;
/// Grounds the mocked merge gate against the actual task session and private
/// Unix staging. The only remote push and forge mutator are local fixtures.
pub(super) async fn run(
    home: &Path,
    main: &Path,
    task: &Path,
    caveats: &Caveats,
    session: &WorktreeSession,
) {
    let bin = home.join("bin");
    let git = bin.join("git");
    let oid = real_git_output(task, &["rev-parse", "HEAD"]);
    let landed = "1111111111111111111111111111111111111111";
    let fixture = std::env::current_exe().unwrap();
    // The worker verifies the Git process image; a shell script is observed
    // as its interpreter. Use this fixture's executable for the stand-in.
    std::fs::copy(&fixture, &git).unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o700)).unwrap();
    newt_core::process_env::set_var("XDG_BIN_HOME", bin.to_str().unwrap());
    let push_witness = home.join("fixture-push");
    let gh = bin.join("gh");
    let calls = home.join("merge-calls");
    let preflight = serde_json::json!({"data":{"repository":{"nameWithOwner":"fixture/repo","pullRequest":{
        "id":"PR_fixture","number":7,"state":"OPEN","isDraft":false,
        "isMergeQueueEnabled":false,"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN",
        "headRefOid":oid,"title":"Fixture","commits":{"nodes":[{"commit":{
            "oid":oid,"statusCheckRollup":{"contexts":{"totalCount":1,"pageInfo":{"hasNextPage":false},
            "nodes":[{"__typename":"CheckRun","status":"COMPLETED","conclusion":"SUCCESS"}]}}
        }}]}
    }}}});
    let merge = serde_json::json!({"data":{"mergePullRequest":{"pullRequest":{"id":"PR_fixture","state":"MERGED","mergeCommit":{"oid":landed}}}}});
    std::fs::write(
        &gh,
        format!(
            r#"#!/bin/sh
[ "$GH_CONFIG_DIR" = '{config}' ] || exit 2
read -r marker < "$GH_CONFIG_DIR/config.yml" && [ "$marker" = fake-config-marker ] || exit 3
case "$PWD" in '{staging}'/*) ;; *) exit 4 ;; esac
case "$1 $2" in
    'pr create')
        printf 'create\n' >> '{calls}'
        printf '%s\n' 'https://github.com/fixture/repo/pull/7'
        ;;
    'api graphql')
        [ "$3 $4 $5" = '--hostname github.com -f' ] || exit 5
        case "$6" in
            query=query*)
                printf 'preflight\n' >> '{calls}'
                printf '%s\n' '{preflight}'
                ;;
            query=mutation*)
                [ "$7 $8 $9 ${{10}}" = '-f id=PR_fixture -f head={oid}' ] || exit 6
                printf 'merge\n' >> '{calls}'
                printf '%s\n' '{merge}'
                ;;
            *) exit 7 ;;
        esac
        ;;
    *) exit 8 ;;
esac
printf '%s\n' 'fixture-diagnostic-must-not-leak' >&2
"#,
            config = home.join("fake-gh-config").display(),
            staging = home.join("staging").canonicalize().unwrap().display(),
            calls = calls.display()
        ),
    )
    .unwrap();

    let mut operator = Operator::new(true);
    let out =
        dispatch_with_operator(session, main, caveats, "git push origin", &mut operator).await;
    assert!(out.contains(&format!("pushed {oid}")), "{out}");
    assert!(operator
        .asked
        .last()
        .is_some_and(|question| question.contains(&oid)));
    operator.asked.clear();
    assert_eq!(
        std::fs::read_to_string(&push_witness).unwrap(),
        format!("{oid}:refs/heads/task")
    );
    let out = dispatch_with_operator(
        session,
        main,
        caveats,
        "gh pr create --title Fixture --body Fixture",
        &mut operator,
    )
    .await;
    assert!(
        out.contains("pr_created https://github.com/fixture/repo/pull/7"),
        "{out}"
    );
    assert_eq!(operator.asked.len(), 1);
    assert!(operator.asked[0].contains("Fixture"));
    let mut operator = Operator::new(false);
    let wrong =
        dispatch_with_operator(session, main, caveats, "gh pr merge 8", &mut operator).await;
    assert!(
        wrong.contains("no mergeable PR receipt from this task"),
        "{wrong}"
    );
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), "create\n");
    operator.asked.clear();
    let refused =
        dispatch_with_operator(session, main, caveats, "gh pr merge 7", &mut operator).await;
    assert!(
        refused.contains("operator did not approve squash merge"),
        "{refused}"
    );
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap(),
        "create\npreflight\n"
    );
    assert_eq!(operator.asked.len(), 1);
    operator.allow = true;
    operator.asked.clear();
    let out = dispatch_with_operator(session, main, caveats, "gh pr merge 7", &mut operator).await;
    assert!(
        out.contains("pr_merged https://github.com/fixture/repo/pull/7"),
        "{out}"
    );
    assert!(
        out.contains(landed) && !out.contains("fixture-diagnostic-must-not-leak"),
        "{out}"
    );
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap(),
        "create\npreflight\npreflight\nmerge\n"
    );
    assert_eq!(operator.asked.len(), 1);
    for expected in ["fixture/repo", "#7", "Fixture", &oid, "1 successful"] {
        assert!(operator.asked[0].contains(expected), "{:?}", operator.asked);
    }
    println!("GOVERNED_PR_MERGE_CONFIRMED");

    // Exercise the same attached task, with its prior grants and completed
    // push, through the real dispatcher, local hook and staged Git image.
    for allow in [false, true] {
        operator.publication = Some(allow);
        operator.asked.clear();
        let out = dispatch_with_operator(
            session,
            main,
            caveats,
            "git push origin --delete task",
            &mut operator,
        )
        .await;
        assert_eq!(push_witness.exists(), !allow, "{out}");
        let choices = operator
            .asked
            .iter()
            .filter(|q| q.contains("Delete this remote"))
            .collect::<Vec<_>>();
        assert_eq!(choices.len(), 1, "{out} {:?}", operator.asked);
        for expected in ["Delete", "github.com/fixture/repo", "refs/heads/task", &oid] {
            assert!(choices[0].contains(expected), "{:?}", operator.asked);
        }
        assert!(
            out.contains(if allow {
                "Verified absent"
            } else {
                "did not approve"
            }),
            "{out}"
        );
        assert_eq!(real_git_output(task, &["rev-parse", "HEAD"]), oid);
    }
    println!("GOVERNED_REMOTE_DELETE_CONFIRMED");
}
