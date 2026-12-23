// #2740 regression tests, included in the existing isolated broker fixture.

/// #2740: literal base/head assertions and output wrappers reach approval.
#[test]
fn issue_2740_literal_pr_create_reaches_operator_approval() {
    let _env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    git(
        repo.path(),
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    for source in [
        "gh pr create --base main --head task --title 'A title' --body 'A body'",
        "gh pr create --base=main --head=task --title='A title' --body='A body' 2>&1",
        "gh pr create --title='A title' --body='A body' --head=task --base=main 2>&1 | head -5",
    ] {
        let mut gate = Gate {
            allow: true,
            requests: vec![],
        };
        let plan = plan_pr_create_test(
            source,
            repo.path(),
            &with_net(&[repo.path()], Scope::only([])),
            &mut Some(&mut gate),
        )
        .unwrap();
        assert_eq!(
            (
                plan.base.as_str(),
                plan.head.as_str(),
                plan.title.as_str(),
                plan.body.as_str()
            ),
            ("main", "task", "A title", "A body")
        );
        assert_eq!(gate.requests.len(), 1);
        assert_eq!(gate.requests[0].target, "github.com");
        assert!(gate.requests[0].reason.contains("A title"));
        assert!(gate.requests[0].reason.contains("A body"));
    }
}

/// Shepherd can ask gh to fill the body from the published work, retaining
/// its own PR title. Without a matching draft the broker must not publish.
#[test]
fn shepherd_fill_requires_a_matching_publication() {
    let _env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    git(
        repo.path(),
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    let error = plan_pr_create_test(
        "gh pr create --title 'Split the parser' --fill",
        repo.path(),
        &read_only(&[repo.path()]),
        &mut None,
    )
    .unwrap_err();
    assert!(error.contains("no matching shepherd draft"), "{error}");
}

/// An invented model description cannot enter a filled PR. The argv sent
/// to gh and the operator's preview must carry the same observed facts.
#[test]
fn shepherd_fill_sends_the_prepared_body_only_for_the_pushed_head() {
    if !fence() {
        return;
    }
    let env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    let path = repo.path();
    let head = git(path, &["rev-parse", "HEAD"]);
    let session = crate::worktree_adoption::WorktreeSession::default();
    let draft = "Committed files\n\n    parser.rs | 2 +-\n    cargo check exited 0";
    session.record_shepherd_draft(
        path,
        "task",
        crate::worktree_adoption::ShepherdDraft {
            base: "main".into(),
            oid: head.clone(),
            body: draft.into(),
        },
    );
    session.record_broker_push(
        path,
        &crate::git_staging::Outcome::Pushed {
            oid: head.clone(),
            owner: "o".into(),
            name: "r".into(),
            branch: "task".into(),
        },
    );
    let saved = env.home.path().join("body");
    std::fs::write(env.gh(), format!("#!/bin/sh\nfor word do last=$word; done\nprintf '%s' \"$last\" > '{}'\necho https://github.com/o/r/pull/7\n", saved.display())).unwrap();
    let caveats = with_net(&[path], Scope::only([]));
    let mut gate = Gate {
        allow: true,
        requests: vec![],
    };
    let mut publish = || {
        execute_session_pr_create(
            "gh pr create --title split --fill",
            path,
            &caveats,
            &mut Some(&mut gate),
            None,
            Some((&session, path.into())),
        )
        .0
    };
    assert!(publish().contains("pr_created"));
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), draft);
    session.record_broker_push(
        path,
        &crate::git_staging::Outcome::RemoteDeleted {
            oid: head.clone(),
            owner: "O".into(),
            name: "R".into(),
            branch: "task".into(),
        },
    );
    assert!(publish().contains("no matching shepherd draft"));
    session.record_broker_push(
        path,
        &crate::git_staging::Outcome::Pushed {
            oid: head,
            owner: "o".into(),
            name: "r".into(),
            branch: "task".into(),
        },
    );
    commit(path, "later", "a different tree\n");
    assert!(publish().contains("no matching shepherd draft"));
    assert_eq!(gate.requests.len(), 1);
    for line in draft.split('\n') {
        assert!(gate.requests[0].reason.contains(&format!("\n  {line:?}")));
    }
}

/// #2740: every refusal names a safe reason and exact supported command,
/// without reflecting model-controlled flags or repository values.
#[test]
fn issue_2740_pr_create_refusals_are_actionable_and_safe() {
    if !fence() {
        return;
    }
    let _env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    git(
        repo.path(),
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    for (source, reason) in [
        (
            "gh pr create --base private-base --head task --title t --body b",
            "--base must match the repository default branch",
        ),
        (
            "gh pr create --base main --head private-head --title t --body b",
            "--head must match the checked-out branch",
        ),
        ("gh pr create --body b", "--title is required"),
        ("gh pr create --title t", "--body is required"),
        (
            "gh pr create --title t --body b --private-flag",
            "unsupported gh pr create flag",
        ),
        (
            "gh pr create --title t --body b > private-output",
            "redirect",
        ),
    ] {
        let mut gate = Gate {
            allow: true,
            requests: vec![],
        };
        let out = execute_governed_pr_create(
            source,
            repo.path(),
            &with_net(&[repo.path()], Scope::only([])),
            &mut Some(&mut gate),
            None,
        );
        assert!(out.contains(reason), "{source}: {out}");
        assert!(out.contains("gh pr create --base <default-branch> --head <current-branch> --title '<title>' --body '<body>'"), "{out}");
        assert!(!out.contains("private-"), "untrusted bytes leaked: {out}");
        assert!(gate.requests.is_empty(), "invalid request reached approval");
    }
}

/// #2740: approval is followed by the existing staged gh executor. The fake
/// gh records argv; no request is sent to GitHub. #3720: `--draft`, which
/// used to be refused, reaches gh and is named in the approval.
#[test]
fn issue_2740_approved_pr_create_uses_verified_branches() {
    if !fence() {
        return;
    }
    let env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    git(
        repo.path(),
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    let argv = env.home.path().join("pr-argv");
    std::fs::write(
        env.gh(),
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho 'https://github.com/o/r/pull/7'\n",
            argv.display()
        ),
    )
    .unwrap();
    for (command, asked, flag) in [
        (
            "gh pr create --base=main --head=task --title='A title' --body='A body' 2>&1 | head -1",
            "open a PR on o/r",
            "",
        ),
        (
            "gh pr create --draft --title 'A title' --body 'A body'",
            "open a draft PR on o/r",
            "--draft\n",
        ),
    ] {
        let mut gate = Gate {
            allow: true,
            requests: vec![],
        };
        let (out, _) = dispatch_run_command_with_gate(
            repo.path(),
            command,
            &with_net(&[repo.path()], Scope::only([])),
            Some(&mut gate),
        );
        assert!(
            out.contains("pr_created https://github.com/o/r/pull/7"),
            "{out}"
        );
        assert_eq!(gate.requests.len(), 1);
        assert!(gate.requests[0].reason.starts_with(asked), "{command}");
        assert_eq!(std::fs::read_to_string(&argv).unwrap(), format!("pr\ncreate\n--repo\ngithub.com/o/r\n--base\nmain\n--head\ntask\n--title\nA title\n--body\nA body\n{flag}"));
    }
}

/// #2740: use the linked worktree's HEAD and the recorded non-main default,
/// not the primary checkout or a hard-coded fallback.
#[test]
fn issue_2740_linked_worktree_and_non_main_default() {
    let _env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    git(repo.path(), &["branch", "-m", "main", "trunk"]);
    git(
        repo.path(),
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/trunk",
        ],
    );
    let linked = tempdir();
    let worktree = linked.path().join("linked");
    git(
        repo.path(),
        &[
            "worktree",
            "add",
            "-b",
            "linked-task",
            worktree.to_str().unwrap(),
        ],
    );
    let plan = plan_pr_create_test(
        "gh pr create --base=trunk --head=linked-task --title=t --body=b",
        &worktree,
        &read_only(&[repo.path(), &worktree]),
        &mut None,
    )
    .unwrap();
    assert_eq!(
        (plan.base.as_str(), plan.head.as_str()),
        ("trunk", "linked-task")
    );
    let error = plan_pr_create_test(
        "gh pr create --base=trunk --head=task --title=t --body=b",
        &worktree,
        &read_only(&[repo.path(), &worktree]),
        &mut None,
    )
    .unwrap_err();
    assert!(error.contains("--head must match"), "{error}");
}

/// #2740: unknown branch authority and declined approval explain the next
/// action without running gh or leaking the rejected command's content.
#[test]
fn issue_2740_unknown_default_and_denied_approval_explain_refusal() {
    if !fence() {
        return;
    }
    let _env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    let source = "gh pr create --title=t --body=b 2>&1 | head -1";
    let mut gate = Gate {
        allow: false,
        requests: vec![],
    };
    let out = execute_governed_pr_create(
        source,
        repo.path(),
        &with_net(&[repo.path()], Scope::only([])),
        &mut Some(&mut gate),
        None,
    );
    assert!(
        out.contains("an operator must approve PR creation"),
        "{out}"
    );
    assert!(out.contains(PR_CREATE_RETRY), "{out}");
    assert_eq!(gate.requests.len(), 1);
    gate.requests.clear();
    git(
        repo.path(),
        &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"],
    );
    let out = execute_governed_pr_create(
        source,
        repo.path(),
        &with_net(&[repo.path()], Scope::only([])),
        &mut Some(&mut gate),
        None,
    );
    assert!(
        out.contains("repository default branch is unknown"),
        "{out}"
    );
    assert!(out.contains(PR_CREATE_RETRY), "{out}");
    assert!(gate.requests.is_empty());
}

/// #2740: ambiguous flags and executable shell shapes stay outside approval.
#[test]
fn issue_2740_ambiguous_or_dynamic_commands_are_refused() {
    if !fence() {
        return;
    }
    let _env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    for source in [
        "gh pr create --title t --body b --head task --head other",
        "gh pr create --title --body b",
        "gh pr create --title=t --body",
        "gh pr create --title='' --body=b",
        "gh pr create --title=t --body=b --base",
        "gh pr create --title=t --body=b --head",
        "gh pr create --title=$SECRET --body=b",
        "gh pr create --title=t --body=$(id)",
        "gh pr create --title=t --body=b && head -1",
        "gh pr create --title=t --body=b | head private-file",
        "TOKEN=private-secret gh pr create --title=t --body=b",
    ] {
        let mut gate = Gate {
            allow: true,
            requests: vec![],
        };
        let out = execute_governed_pr_create(
            source,
            repo.path(),
            &with_net(&[repo.path()], Scope::only([])),
            &mut Some(&mut gate),
            None,
        );
        assert!(out.contains("refused:"), "{source}: {out}");
        assert!(out.contains(PR_CREATE_RETRY), "{source}: {out}");
        assert!(!out.contains("private-"), "{out}");
        assert!(gate.requests.is_empty(), "{source}");
    }
}

/// #2740: parsing flags must preserve ordinary dash-prefixed Markdown data.
#[test]
fn issue_2740_literal_title_and_body_content_is_preserved() {
    let _env = BrokerEnv::new();
    let repo = repo_on_feature_branch();
    let plan = plan_pr_create_test(
        "gh pr create --title '- title' --body '- body'",
        repo.path(),
        &read_only(&[repo.path()]),
        &mut None,
    )
    .unwrap();
    assert_eq!(plan.title, "- title");
    assert_eq!(plan.body, "- body");
}
