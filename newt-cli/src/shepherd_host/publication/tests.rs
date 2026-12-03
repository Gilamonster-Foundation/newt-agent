use super::*;
use content_addressable::RawContentId;

/// Ground the staged-gh fixture's prepared text in a real Git range. The
/// publishing checkout has a dirty fix and the session has checked a commit
/// outside the branch; neither belongs in this PR.
#[test]
fn draft_reports_only_committed_changes_and_checks_of_landed_trees() {
    let repo = tempfile::tempdir().unwrap();
    let p = repo.path();
    let run = |args: &[&str]| git(p, args).unwrap();
    run(&["init", "-q", "-b", "trunk"]);
    std::fs::write(p.join("parser.rs"), "old\n").unwrap();
    let commit = |message| {
        run(&["add", "-A"]);
        run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            message,
        ]);
    };
    commit("base");
    run(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
    run(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/trunk",
    ]);
    run(&["checkout", "-qb", "topic"]);
    std::fs::write(p.join("parser.rs"), "new\n").unwrap();
    commit("run all tests");
    let first = run(&["rev-parse", "--short", "HEAD"]);
    let tree = run(&["rev-parse", "HEAD^{tree}"]);
    std::fs::write(p.join("second.txt"), "landed later\n").unwrap();
    commit("a second step");
    let last = run(&["rev-parse", "--short", "HEAD"]);
    std::fs::write(p.join("uncommitted.txt"), "operator edit\n").unwrap();
    run(&["add", "uncommitted.txt"]);
    let checked = |cmd: &str| {
        vec![Check {
            command: cmd.into(),
            exit: Some(0),
            output: RawContentId::from_content(b"ok"),
        }]
    };
    let checks = LandingChecks::from([
        ((first.clone(), tree.clone()), checked("cargo check")),
        ((last, "other-tree".into()), checked("cargo test")),
        (("absent".into(), tree), checked("just cov-ci")),
    ]);
    let prepared = draft(p, "topic", &checks).unwrap();
    assert_eq!(prepared.base, "trunk");
    assert_eq!(prepared.oid, run(&["rev-parse", "HEAD"]));
    for fact in ["parser.rs", "second.txt", &first, "exit 0  cargo check"] {
        assert!(prepared.body.contains(fact), "{}", prepared.body);
    }
    assert!(prepared.body.contains(&format!("{first}  run all tests")));
    assert!(!prepared
        .body
        .split_once("## Test plan")
        .unwrap()
        .1
        .contains("run all tests"));
    for unsupported in ["uncommitted", "cargo test", "cov-ci"] {
        assert!(!prepared.body.contains(unsupported), "{}", prepared.body);
    }
    let unknown = draft(p, "topic", &LandingChecks::new()).unwrap();
    assert!(unknown
        .body
        .contains("No acceptance check result was recorded"));
}
