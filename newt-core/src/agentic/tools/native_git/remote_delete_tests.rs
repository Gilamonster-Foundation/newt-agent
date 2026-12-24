// Ground the remote-delete approval, stale-tip refusal and absence check
// against a disposable local bare Git repository. Replace only the planned
// destination, exactly as the smart-HTTP push tests do.
struct DeleteReview<'a> {
    questions: Vec<String>,
    approve: bool,
    move_remote: Option<&'a Path>,
}

impl PermissionGate for DeleteReview<'_> {
    fn requires_publication_review(&self) -> bool {
        true
    }

    fn ask_dependency_fetch(&mut self, _: &Caveats, _: &PermissionRequest) -> PermissionDecision {
        panic!("unexpected dependency permission")
    }

    fn ask(&mut self, _: &[PermissionRequest]) -> PermissionDecision {
        panic!("saved network permission already covers GitHub")
    }

    fn ask_question(&mut self, _: &str) -> newt_policy::HumanQuestionOutcome {
        panic!("the operator must see a one-time decision")
    }

    fn ask_choice(
        &mut self,
        question: &str,
        choices: &[newt_policy::permissions::ChoiceSpec],
    ) -> newt_policy::HumanQuestionOutcome {
        assert_eq!(
            choices.iter().map(|c| (c.id, c.key)).collect::<Vec<_>>(),
            [("allow_once", "y"), ("deny", "n")]
        );
        assert_eq!(choices[0].role, newt_interaction::SemanticRole::Allow);
        assert_eq!(choices[1].role, newt_interaction::SemanticRole::Deny);
        self.questions.push(question.into());
        if let Some(remote) = self.move_remote.take() {
            git(
                remote,
                &["update-ref", "refs/heads/task", "refs/heads/main"],
            );
        }
        newt_policy::HumanQuestionOutcome::Answer(
            if self.approve { "allow_once" } else { "deny" }.into(),
        )
    }
}

#[test]
fn remote_delete_requires_separate_review_and_cannot_delete_a_replacement_tip() {
    if !fence() {
        return;
    }
    let _env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    let cwd = repo.path();
    let caveats = read_only(&[cwd]);
    let source = "git push origin --delete task";
    let command = GovernedCommand::parse(source).unwrap();
    let before = refs(cwd);
    let oid = git(cwd, &["rev-parse", "task"]);
    let output = execute_governed_push(source, cwd, &caveats, &mut None, None);
    assert!(output.contains("interactive operator"), "{output}");
    for invalid in [
        "git push origin --delete other",
        "git push origin --delete main",
    ] {
        assert!(plan_push_test(invalid, cwd, &caveats, &mut None).is_err());
    }
    let mut plan = plan_push_test(source, cwd, &caveats, &mut None).unwrap();
    assert!(plan.delete);
    assert_eq!(
        remote_delete::hook_input(&plan),
        format!("(delete) {} refs/heads/task {oid}\n", "0".repeat(oid.len()))
    );
    let remote = tempdir();
    let path = remote.path();
    git(cwd, &["clone", "--bare", "-q", ".", path.to_str().unwrap()]);
    plan.url = path.to_str().unwrap().into();
    let mut review = DeleteReview {
        questions: vec![],
        approve: false,
        move_remote: None,
    };
    let run = |review: &mut DeleteReview| {
        let slot = std::sync::OnceLock::new();
        let (text, result) =
            remote_delete::execute(&command, &plan, &mut Some(review), Some(&slot));
        assert!(!text.contains(CANARY));
        assert_eq!(
            result == crate::ExecOutcome::Passed,
            matches!(
                slot.get(),
                Some(crate::git_staging::Outcome::RemoteDeleted { .. })
            )
        );
        (text, result)
    };
    // A stale local origin/HEAD must not permit deleting the live default.
    assert!(run(&mut review).0.contains("default branch"));
    assert!(review.questions.is_empty());
    git(path, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let old_main = git(path, &["rev-parse", "main"]);
    assert_eq!(run(&mut review).1, crate::ExecOutcome::Denied);
    assert_eq!(git(path, &["rev-parse", "task"]), oid);
    assert_eq!(review.questions.len(), 1);
    for expected in ["Delete", "github.com/o/r", "refs/heads/task", &oid] {
        assert!(review.questions[0].contains(expected));
    }
    review.approve = true;
    review.move_remote = Some(path);
    assert_eq!(run(&mut review).1, crate::ExecOutcome::Failed);
    assert_eq!(git(path, &["rev-parse", "task"]), old_main);
    assert_eq!(run(&mut review).1, crate::ExecOutcome::Denied);
    assert_eq!(review.questions.len(), 2);
    git(path, &["update-ref", "refs/heads/task", &oid]);
    let (text, outcome) = run(&mut review);
    assert_eq!(outcome, crate::ExecOutcome::Passed, "{text}");
    assert!(text.contains("deleted") && text.contains(&oid), "{text}");
    assert_eq!(
        git(path, &["for-each-ref", "--format=%(refname)", "refs/heads"]),
        "refs/heads/main"
    );
    assert_eq!(git(path, &["rev-parse", "main"]), old_main);
    assert_eq!(refs(cwd), before);
    assert!(run(&mut review).0.contains("already absent"));
    assert_eq!(review.questions.len(), 3);
}

#[test]
fn remote_delete_rejection_never_suggests_republishing() {
    if !fence() {
        return;
    }
    let _env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    for cmd in [
        "git push --delete origin task && git ls-remote origin",
        "git push origin :task",
        "git push -d origin task other",
    ] {
        let output = execute_governed_push(
            cmd,
            repo.path(),
            &read_only(&[repo.path()]),
            &mut None,
            None,
        );
        assert!(!output.contains(PUSH_RETRY), "{output}");
        assert!(output.contains(remote_delete::USAGE), "{output}");
    }
}
