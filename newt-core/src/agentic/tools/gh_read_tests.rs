//! In-memory acceptance through the production run_command dispatcher.
use super::command_probe::Probe;
use super::*;
use std::sync::atomic::Ordering;

impl Probe {
    pub(in crate::agentic::tools) async fn run(
        &self,
        host: &str,
        argv: &[String],
    ) -> Result<native_git::gh_read::ReadOutcome, String> {
        self.host.fetch_add(1, Ordering::SeqCst);
        self.calls
            .lock()
            .unwrap()
            .push((host.into(), argv.to_vec()));
        let next = self.reads.lock().unwrap().pop_front();
        if let Some((stdout, code, delay)) = next {
            tokio::time::sleep(delay).await;
            return Ok(native_git::gh_read::ReadOutcome {
                stdout,
                code: Some(code),
            });
        }
        Ok(native_git::gh_read::ReadOutcome {
            stdout: self.output.clone(),
            code: Some(self.exit_code),
        })
    }
}

#[derive(Default)]
struct Gate(Vec<PermissionRequest>);
impl PermissionGate for Gate {
    fn ask_dependency_fetch(
        &mut self,
        _prepared: &newt_policy::caveats::Caveats,
        _request: &newt_policy::permissions::PermissionRequest,
    ) -> newt_policy::permissions::PermissionDecision {
        newt_policy::permissions::PermissionDecision::Deny
    }
    fn ask_question(&mut self, _: &str) -> HumanQuestionOutcome {
        panic!("read broker must not ask a freeform question")
    }
    fn ask(&mut self, requests: &[PermissionRequest]) -> PermissionDecision {
        self.0.extend_from_slice(requests);
        PermissionDecision::Deny
    }
}

/// #3089: launch grants must reach a host-enforcing read broker, not the
/// confined child whose network scope is necessarily deny-all. Resources at
/// the dispatch boundaries are in-memory; no directory, executable or server
/// is consulted. The ignored real broker ground verifies these stand-ins.
#[tokio::test]
async fn launch_granted_gh_issue_view_uses_host_broker_without_prompts() {
    let _env = crate::process_env::lock();
    let probe = Probe::default();
    let mut gate = Gate::default();
    let caveats = crate::Caveats {
        net: crate::Scope::only(["github.com".into(), "api.github.com".into()]),
        fs_write: crate::Scope::only(["/virtual-workspace".into()]),
        ..crate::Caveats::top()
    };
    let mut display = ToolDisplay::new(Vec::<u8>::new(), false, 80, 20, false);
    let result = execute_tool_inner(
        &mut display,
        "run_command",
        &serde_json::json!({"command": "gh issue view 1 -R owner/repo"}),
        "/virtual-workspace",
        false,
        20,
        &caveats,
        &mut crate::agentic::NoMcp,
        ToolCollaborators {
            command_probe: Some(&probe),
            permission_gate: Some(&mut gate),
            ..Default::default()
        },
        false,
        PromptDisposition::Act,
    )
    .await;
    assert_eq!(
        probe.host.load(Ordering::SeqCst),
        1,
        "launch-granted gh issue view did not reach the host broker: {result}"
    );
    assert_eq!(probe.confined.load(Ordering::SeqCst), 0);
    assert!(
        gate.0.is_empty(),
        "launch grants must avoid permission prompts"
    );
    assert!(result.contains("issue 1"), "{result}");
}

async fn dispatch(
    command: &str,
    caveats: &crate::Caveats,
    probe: &Probe,
    gate: &mut dyn PermissionGate,
) -> String {
    let _env = crate::process_env::lock();
    let mut display = ToolDisplay::new(Vec::<u8>::new(), false, 80, 20, false);
    execute_tool_inner(
        &mut display,
        "run_command",
        &serde_json::json!({"command": command}),
        "/virtual-workspace",
        false,
        20,
        caveats,
        &mut crate::agentic::NoMcp,
        ToolCollaborators {
            command_probe: Some(probe),
            permission_gate: Some(gate),
            ..Default::default()
        },
        false,
        PromptDisposition::Act,
    )
    .await
}
/// #3377: a merge attempt must reach the merge broker, not the fallback
/// shell or the generic unsupported-gh refusal.
#[tokio::test]
async fn gh_merge_without_session_receipt_or_with_flags_never_spawns() {
    for (cmd, reason) in [
        ("gh pr merge 7", "no mergeable PR receipt from this task"),
        (
            "gh pr merge 7 --admin",
            "expected standalone gh pr merge <number>",
        ),
        (
            "gh pr view 7; gh pr merge 7",
            "expected standalone gh pr merge <number>",
        ),
    ] {
        let probe = Probe::default();
        let mut gate = Gate::default();
        let result = dispatch(cmd, &granted(), &probe, &mut gate).await;
        assert_eq!(probe.confined.load(Ordering::SeqCst), 0, "{cmd}: {result}");
        assert_eq!(probe.host.load(Ordering::SeqCst), 0, "{cmd}: {result}");
        assert!(result.contains(reason), "{cmd}: {result}");
        assert!(gate.0.is_empty());
    }
}

fn granted() -> crate::Caveats {
    crate::Caveats {
        net: crate::Scope::only(["github.com".into(), "api.github.com".into()]),
        fs_write: crate::Scope::only(["/virtual-workspace".into()]),
        ..crate::Caveats::top()
    }
}

#[tokio::test]
async fn gh_read_allowlist_rebuilds_argv_and_pins_the_repository() {
    for (command, expected) in [
        (
            "gh issue view 1 -R owner/repo --comments",
            vec!["issue", "view", "1", "--comments"],
        ),
        (
            "gh issue list --limit=7 --state closed",
            vec!["issue", "list", "--limit", "7", "--state", "closed"],
        ),
        (
            "gh issue list --state open --milestone v0.9.0 --limit 100",
            vec![
                "issue",
                "list",
                "--state",
                "open",
                "--milestone",
                "v0.9.0",
                "--limit",
                "100",
            ],
        ),
        (
            "gh issue list --state open --search '0.9.0 in:title' --limit 50",
            vec![
                "issue",
                "list",
                "--state",
                "open",
                "--search",
                "0.9.0 in:title",
                "--limit",
                "50",
            ],
        ),
        (
            "gh issue list -m 'Release 4' -S=bug --json number,title",
            vec![
                "issue",
                "list",
                "--milestone",
                "Release 4",
                "--search",
                "bug",
                "--json",
                "number,title",
            ],
        ),
        (
            "gh issue status --json title,number",
            vec!["issue", "status", "--json", "title,number"],
        ),
        ("gh pr view 1 -c", vec!["pr", "view", "1", "--comments"]),
        (
            "gh pr list -L 4 -s merged",
            vec!["pr", "list", "--limit", "4", "--state", "merged"],
        ),
        (
            "gh pr list --repo owner/repo --head feat/publish --state all",
            vec!["pr", "list", "--head", "feat/publish", "--state", "all"],
        ),
        (
            "gh pr list -H fix/42 --json number,state",
            vec!["pr", "list", "--head", "fix/42", "--json", "number,state"],
        ),
        (
            "gh pr list --head=docs/guide",
            vec!["pr", "list", "--head", "docs/guide"],
        ),
        (
            "gh pr status --conflict-status",
            vec!["pr", "status", "--conflict-status"],
        ),
        (
            "gh pr diff 1 --name-only --patch",
            vec!["pr", "diff", "1", "--name-only", "--patch"],
        ),
        (
            "gh pr checks 1 --required",
            vec!["pr", "checks", "1", "--required"],
        ),
        (
            "/untrusted/gh issue view 1 2>&1 | head -1; echo done",
            vec!["issue", "view", "1"],
        ),
    ] {
        let probe = Probe::default();
        let mut gate = Gate::default();
        let out = dispatch(command, &granted(), &probe, &mut gate).await;
        assert!(out.contains("issue 1"), "{command}: {out}");
        assert!(gate.0.is_empty());
        let calls = probe.calls.lock().unwrap();
        let mut expected: Vec<String> = expected.into_iter().map(str::to_owned).collect();
        expected.extend(["--repo".into(), "github.com/owner/repo".into()]);
        assert_eq!(
            calls.as_slice(),
            &[("github.com".into(), expected)],
            "{command}"
        );
        assert_eq!(probe.confined.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn several_issue_numbers_explain_the_single_view_limit_before_any_prompt() {
    let probe = Probe::default();
    let mut gate = Gate::default();
    let output = dispatch(
        "gh issue view 7 11 19 --json number,milestone",
        &granted(),
        &probe,
        &mut gate,
    )
    .await;
    assert!(
        output.contains("one issue number") && output.contains("gh issue list --milestone"),
        "{output}"
    );
    assert!(gate.0.is_empty());
    assert_eq!(probe.host.load(Ordering::SeqCst), 0);
    assert_eq!(probe.confined.load(Ordering::SeqCst), 0);
}

/// #3857: the search CLI takes OWNER/REPO, while the staged process gets
/// its host from GH_HOST. Both must refer to the same approved repository.
#[tokio::test]
async fn issue_search_stays_on_one_approved_repository() {
    for (command, host, expected) in [
        (
            "gh search issues '0.9.0' --repo owner/repo --state open --limit 50 2>&1 | head -60",
            "github.com",
            vec![
                "search",
                "issues",
                "0.9.0",
                "--state",
                "open",
                "--limit",
                "50",
                "--repo",
                "owner/repo",
            ],
        ),
        (
            "gh search issues --milestone='Release 4' --json number,title",
            "github.com",
            vec![
                "search",
                "issues",
                "--milestone",
                "Release 4",
                "--json",
                "number,title",
                "--repo",
                "owner/repo",
            ],
        ),
        (
            "gh search issues -R forge.example/other/repo 'crash logs' -L 7",
            "forge.example",
            vec![
                "search",
                "issues",
                "crash logs",
                "--limit",
                "7",
                "--repo",
                "other/repo",
            ],
        ),
    ] {
        let probe = Probe::default();
        let mut gate = Gate::default();
        let out = dispatch(command, &crate::Caveats::top(), &probe, &mut gate).await;
        assert!(out.contains("issue 1"), "{command}: {out}");
        let calls = probe.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, host);
        assert_eq!(calls[0].1, expected);
        assert_eq!(probe.confined.load(Ordering::SeqCst), 0);
        assert!(gate.0.is_empty());
    }
}

#[tokio::test]
async fn gh_read_missing_hosts_prompt_before_any_host_execution() {
    for (command, hosts, target) in [
        (
            "gh search issues 'bug' -R otherhost/o/r",
            vec!["github.com"],
            "otherhost",
        ),
        (
            "gh issue list -m 4 -R o/r",
            vec!["github.com"],
            "api.github.com",
        ),
        (
            "gh issue view 1 -R owner/repo",
            vec!["github.com"],
            "api.github.com",
        ),
        (
            "gh issue view 1 -R otherhost/o/r",
            vec!["github.com", "api.github.com"],
            "otherhost",
        ),
        (
            "gh issue view 1",
            vec!["github.com", "api.github.com"],
            "otherhost",
        ),
        (
            "gh issue view 1 -R tenant.ghe.com/o/r",
            vec!["tenant.ghe.com"],
            "api.tenant.ghe.com",
        ),
    ] {
        let probe = Probe {
            remote: "otherhost/o/r".into(),
            ..Default::default()
        };
        let mut caveats = granted();
        caveats.net = crate::Scope::only(hosts.into_iter().map(str::to_owned));
        let mut gate = Gate::default();
        let out = dispatch(command, &caveats, &probe, &mut gate).await;
        assert!(out.contains("refused"), "{out}");
        assert_eq!(gate.0.len(), 1, "{command}: {out}");
        assert_eq!(gate.0[0].target, target);
        assert_eq!(probe.host.load(Ordering::SeqCst), 0);
        assert_eq!(probe.confined.load(Ordering::SeqCst), 0);
    }
}

struct AllowGate {
    net: crate::Scope<String>,
    requests: Vec<String>,
}
impl PermissionGate for AllowGate {
    fn ask_dependency_fetch(
        &mut self,
        _prepared: &newt_policy::caveats::Caveats,
        _request: &newt_policy::permissions::PermissionRequest,
    ) -> newt_policy::permissions::PermissionDecision {
        newt_policy::permissions::PermissionDecision::Deny
    }
    fn ask_question(&mut self, _: &str) -> HumanQuestionOutcome {
        panic!("unexpected question")
    }
    fn ask(&mut self, requests: &[PermissionRequest]) -> PermissionDecision {
        self.requests
            .extend(requests.iter().map(|r| r.target.clone()));
        PermissionDecision::Allow(crate::Caveats {
            net: self.net.clone(),
            ..crate::Caveats::top()
        })
    }
}
#[tokio::test]
async fn gh_read_approval_is_authority_and_all_needs_no_prompt() {
    for allow in [true, false] {
        let probe = Probe::default();
        let mut gate = AllowGate {
            net: if allow {
                crate::Scope::All
            } else {
                crate::Scope::none()
            },
            requests: vec![],
        };
        let mut caveats = granted();
        caveats.net = crate::Scope::none();
        let out = dispatch("gh issue view 1 -R owner/repo", &caveats, &probe, &mut gate).await;
        assert_eq!(
            probe.host.load(Ordering::SeqCst),
            usize::from(allow),
            "{out}"
        );
        assert_eq!(
            gate.requests,
            if allow {
                vec!["github.com", "api.github.com"]
            } else {
                vec!["github.com"]
            }
        );
    }
    let probe = Probe::default();
    let mut gate = Gate::default();
    let mut caveats = granted();
    caveats.net = crate::Scope::All;
    let out = dispatch(
        "gh issue view 1 -R otherhost/o/r",
        &caveats,
        &probe,
        &mut gate,
    )
    .await;
    assert!(out.contains("issue 1"), "{out}");
    assert!(gate.0.is_empty());
    assert_eq!(probe.calls.lock().unwrap()[0].0, "otherhost");
}

#[tokio::test]
async fn gh_read_refuses_unsafe_flags_and_shell_topology_without_a_spawn() {
    for command in [
        "gh issue view 1 --web",
        "gh pr view 1 -w",
        "gh pr checks 1 --watch --interval 1",
        "gh issue view 1 --template '{{exec}}'",
        "gh issue list --jq .",
        "gh pr diff 1 --color always",
        "gh issue view 1 --body-file x",
        "gh issue list --limit 101",
        "gh issue list --limit 0",
        "gh issue list --state bogus",
        "gh issue list --head task",
        "gh issue list --milestone x -m other",
        "gh issue list --search=bug -S other",
        "gh issue list --milestone=--web",
        "gh issue list --milestone",
        "gh issue list --search ''",
        "gh issue list --search 'repo:other/project crash'",
        "gh issue list --search 'bug OR org:other'",
        "gh pr list --milestone 4",
        "gh issue view 7 --search title",
        "gh search issues --state all",
        "gh search issues -L 101",
        "gh search issues --web",
        "gh search issues 'repo:other/project'",
        "gh search issues -R o/r -R other/r",
        "gh search issues --include-prs",
        "gh search issues --jq .",
        "gh search issues $(echo search)",
        "gh search issues x && echo done",
        "gh pr view 1 --head task",
        "gh pr list --head other:task",
        "gh pr list --head=--web",
        "gh pr list --head task -H other",
        "gh pr list --head ../other",
        "gh pr list --head 'two words'",
        "gh pr list --head $(echo task)",
        "gh pr list --head",
        "gh issue view https://otherhost/o/r/issues/1",
        "gh pr view branch",
        "gh pr view",
        "gh issue view 1 -R o/r -R otherhost/o/r",
        "gh issue view 1 -R https://otherhost/o/r",
        "gh issue view 1 -R otherhost:443/o/r",
        "gh issue view 1 -R api.github.com/o/r",
        "gh issue view 1 -R www.github.com/o/r",
        "gh issue view 1 -R api.tenant.ghe.com/o/r",
        "gh issue view 1 > output",
        "gh issue view 1 | cat",
        "gh issue view 1 && echo done",
        "gh issue view 1; touch output",
        "GH_HOST=otherhost gh issue view 1",
        "gh issue view $(echo 1)",
    ] {
        let probe = Probe::default();
        let mut gate = Gate::default();
        let out = dispatch(command, &granted(), &probe, &mut gate).await;
        assert!(out.contains("refused"), "{command}: {out}");
        assert_eq!(probe.host.load(Ordering::SeqCst), 0, "{command}");
        assert_eq!(probe.confined.load(Ordering::SeqCst), 0, "{command}");
        assert!(gate.0.is_empty(), "{command}");
    }
}

#[test]
fn gh_read_unlisted_verbs_are_not_brokered() {
    for command in [
        "gh api user",
        "gh api -X DELETE repos/o/r/git/refs/heads/topic",
        "gh alias list",
        "gh extension list",
        "gh auth login",
        "gh search commits",
        "gh repo clone o/r",
        "gh issue edit 1",
        "gh pr create",
        "gh unknown",
        "echo 'gh issue view 1'",
    ] {
        assert!(!native_git::gh_read::recognizes(command), "{command}");
    }
}

/// #3374: a visible but unbrokered gh command must never reach either runner.
/// The real command-shape fixture grounds this simulated refusal in Brush.
#[tokio::test]
async fn unbrokered_gh_refuses_before_dispatch() {
    for command in [
        "gh auth login",
        "gh api user",
        "'/tools/gh.exe' alias list",
        "true; find . -exec gh pr merge 7 {} +",
        "echo $(gh auth status)",
    ] {
        let probe = Probe::default();
        let mut gate = Gate::default();
        let out = dispatch(command, &granted(), &probe, &mut gate).await;
        for hint in [
            "not available to this session",
            "gh issue list",
            "--milestone",
            "--search",
            "gh search issues",
            "gh issue view",
            "gh issue status",
            "gh pr diff",
            "gh pr status",
            "gh pr list --head <branch> --state all",
            "`gh pr create`",
            "task worktree as cwd",
            "`gh pr checks <n>`",
            "`gh pr view <n>`",
            "`gh pr merge <n>`",
        ] {
            assert!(out.contains(hint), "{command}: {out}");
        }
        assert_eq!(out.lines().count(), 1, "{command}: {out}");
        assert!(!out.contains("git push origin --delete"), "{out}");
        assert_eq!(probe.host.load(Ordering::SeqCst), 0, "{command}");
        assert_eq!(probe.confined.load(Ordering::SeqCst), 0, "{command}");
        assert!(gate.0.is_empty(), "{command}");
    }
}

#[tokio::test]
async fn gh_read_requires_exec_and_read_authority_and_bounds_output() {
    for exec in [true, false] {
        let mut caveats = granted();
        if exec {
            caveats.exec = crate::Scope::none();
        } else {
            caveats.fs_read = crate::Scope::none();
        }
        let probe = Probe::default();
        let mut gate = Gate::default();
        let out = dispatch("gh issue view 1 -R o/r", &caveats, &probe, &mut gate).await;
        assert!(out.contains("required"), "{out}");
        assert_eq!(probe.host.load(Ordering::SeqCst), 0);
    }
    let probe = Probe {
        output: "long output\n".repeat(10000),
        ..Default::default()
    };
    let mut gate = Gate::default();
    let out = dispatch("gh issue view 1 -R o/r", &granted(), &probe, &mut gate).await;
    assert!(out.len() < 25000, "output was not capped: {}", out.len());
    let out = dispatch(
        "gh issue view 1 -R o/r | head -1; echo done",
        &granted(),
        &probe,
        &mut gate,
    )
    .await;
    assert_eq!(out, "long output\ndone");
}

#[test]
fn gh_read_literal_origin_ignores_includes_and_rewrites_without_discovery() {
    let config = "[include]\npath = /never/read\n[remote \"origin\"]\nurl = https://github.com/o/r.git\n[url \"https://otherhost/\"]\ninsteadOf = https://github.com/\n";
    assert_eq!(
        crate::git_staging::literal_remote_from_config(config, "remote.origin.url").unwrap(),
        "https://github.com/o/r.git"
    );
    assert!(crate::git_staging::literal_remote_from_config(
        "[include]\npath = /never/read",
        "remote.origin.url"
    )
    .is_err());
}

#[tokio::test]
async fn gh_read_nested_commands_follow_pr_create_recognition_exactly() {
    for (read, create) in [
        ("(gh issue view 1)", "(gh pr create)"),
        ("echo $(gh issue view 1)", "echo $(gh pr create)"),
    ] {
        let recognized = native_git::gh_read::recognizes(read);
        assert_eq!(recognized, git_words::needs_pr_create_broker(create));
        let probe = Probe::default();
        let mut gate = Gate::default();
        let out = dispatch(read, &granted(), &probe, &mut gate).await;
        assert_eq!(probe.host.load(Ordering::SeqCst), 0, "{read}: {out}");
        assert_eq!(
            probe.confined.load(Ordering::SeqCst),
            usize::from(!recognized),
            "{read}: {out}"
        );
        assert!(gate.0.is_empty());
    }
}

#[test]
fn gh_read_literal_arguments_are_not_classified_as_commands() {
    for (source, expected) in [
        ("o/r", "o/r"),
        ("otherhost/o/r", "otherhost/o/r"),
        ("done", "done"),
        ("'two words'", "two words"),
        ("'$(touch file)'", "$(touch file)"),
        ("''", ""),
    ] {
        assert_eq!(
            crate::shell_inspect::literal_shell_word(source).unwrap(),
            expected
        );
    }
    for source in [
        "a b",
        "x; id",
        "x # comment",
        "x > file",
        "$(id)",
        "$HOME",
        "*.rs",
        "{a,b}",
        "x\ny",
        "a && b",
        "~",
        "`id`",
    ] {
        assert!(
            crate::shell_inspect::literal_shell_word(source).is_err(),
            "{source}"
        );
    }
}

#[tokio::test]
async fn gh_read_failed_and_pending_checks_keep_stdout_and_wrapper_status() {
    for code in [1, 8] {
        let probe = Probe {
            output: "build pending\nlint failed\n".into(),
            exit_code: code,
            ..Default::default()
        };
        for (wrapper, expected) in [
            ("", "build pending\nlint failed".to_string()),
            ("; echo status=$?", format!("status={code}")),
            (
                " | head -1; echo status=$?",
                "build pending\nstatus=0".into(),
            ),
        ] {
            let out = dispatch(
                &format!("gh pr checks 1 -R o/r{wrapper}"),
                &granted(),
                &probe,
                &mut Gate::default(),
            )
            .await;
            assert!(out.contains(&expected), "lost read output/status: {out}");
            assert!(out.contains(&format!("(exit {code})")), "{out}");
            assert!(!out.contains("credentials"), "{out}");
        }
    }
}

#[tokio::test]
async fn gh_read_decline_has_one_refused_prefix() {
    let out = dispatch(
        "gh issue view 1 -R otherhost/o/r",
        &granted(),
        &Probe::default(),
        &mut Gate::default(),
    )
    .await;
    assert_eq!(out.matches("refused:").count(), 1, "{out}");
}

#[tokio::test]
async fn gh_read_empty_failures_do_not_blame_credentials_and_large_failures_keep_status() {
    for output in [String::new(), "check pending\n".repeat(10000)] {
        let probe = Probe {
            output,
            exit_code: 8,
            ..Default::default()
        };
        let out = dispatch(
            "gh pr checks 1 -R o/r",
            &granted(),
            &probe,
            &mut Gate::default(),
        )
        .await;
        assert!(out.ends_with("(exit 8)"), "{out}");
        assert!(!out.contains("credentials"));
        if probe.output.is_empty() {
            assert!(out.contains("refused: gh read returned no output"));
        } else {
            assert!(out.len() < 25000, "unbounded read result");
        }
    }
}

#[tokio::test]
async fn dynamic_policy_words_never_reach_shell() {
    for word in ["@(a|b)", "+(x)", "!(x)", "{a}{b,c}", "a=(b c)"] {
        for command in [
            format!("git {word}"),
            format!("git clean {word}"),
            format!("gh {word} list"),
            format!("gh pr {word}"),
        ] {
            let probe = Probe::default();
            let mut gate = Gate::default();
            let result = dispatch(&command, &crate::Caveats::top(), &probe, &mut gate).await;
            assert!(result.contains("refused:"), "{command}: {result}");
            assert_eq!(probe.host.load(Ordering::SeqCst), 0, "{command}");
            assert_eq!(probe.confined.load(Ordering::SeqCst), 0, "{command}");
        }
    }
}

/// #3398: the familiar checks watch command must reach the governed reader.
#[tokio::test(start_paused = true)]
async fn gh_checks_watch_is_admitted() {
    let probe = Probe {
        output: "build\tpass\t1m\thttps://github.com/o/r/actions/runs/1\n".into(),
        ..Default::default()
    };
    let out = dispatch(
        "gh pr checks 7 --watch",
        &granted(),
        &probe,
        &mut Gate::default(),
    )
    .await;
    assert!(!out.contains("refused"), "{out}");
    assert_eq!(probe.host.load(Ordering::SeqCst), 1);
    assert!(out.contains("build\tpass"), "{out}");
    assert!(out.contains("Waited 0s"), "{out}");
}

/// #3370: a plain checks read that finds pending checks says how to wait.
/// In a live run the session polled `gh pr checks <n>` twelve times, got the
/// same pending table each time, and was stopped for making no progress; it
/// never learned that `--watch` exists.
#[tokio::test(start_paused = true)]
async fn a_pending_checks_read_points_to_watch() {
    let pending = check_sequence(&[]);
    let out = dispatch("gh pr checks 7", &granted(), &pending, &mut Gate::default()).await;
    assert!(out.contains("build\tpending"), "{out}");
    assert!(out.contains(native_git::gh_read::PENDING_HINT), "{out}");
    assert!(out.ends_with("(exit 8)"), "{out}");

    // A literal search term must never select the PR-check response path.
    let out = dispatch(
        "gh search issues checks",
        &granted(),
        &pending,
        &mut Gate::default(),
    )
    .await;
    assert!(!out.contains(native_git::gh_read::PENDING_HINT), "{out}");

    let done = Probe {
        output: PASSED_CHECKS.into(),
        ..Default::default()
    };
    let out = dispatch("gh pr checks 7", &granted(), &done, &mut Gate::default()).await;
    assert!(out.contains("build\tpass"), "{out}");
    assert!(!out.contains("--watch"), "{out}");
}

/// #3370: `gh pr checks <n> --watch --fail-fast` is the form a model reaches
/// for. In a live run it was refused ("unsupported gh read argument"), the
/// session concluded that `--watch` was not supported, polled the plain read
/// until the round cap, and left its pull request unmerged.
#[tokio::test(start_paused = true)]
async fn checks_watch_accepts_fail_fast() {
    for command in [
        "gh pr checks 7 --watch --fail-fast",
        "gh pr checks 7 --fail-fast --watch",
    ] {
        let probe = Probe {
            output: PASSED_CHECKS.into(),
            ..Default::default()
        };
        let out = dispatch(command, &granted(), &probe, &mut Gate::default()).await;
        assert!(!out.contains("refused"), "{command}: {out}");
        assert!(out.contains("build\tpass"), "{command}: {out}");
        assert!(
            out.contains("Waited 0s"),
            "{command}: it must have watched: {out}"
        );
    }
    // The watch stops at the first failed check, which is what the flag asks.
    let failing = check_sequence(&[(PENDING_CHECKS, 8), (FAILED_CHECKS, 1), (PASSED_CHECKS, 0)]);
    let out = dispatch(
        "gh pr checks 7 --watch --fail-fast",
        &granted(),
        &failing,
        &mut Gate::default(),
    )
    .await;
    assert!(out.contains("build\tfail"), "{out}");
    assert!(!out.contains("build\tpass"), "{out}");
}

const PENDING_CHECKS: &str = "build\tpending\t0\thttps://github.com/o/r/actions/runs/1\n";
const PASSED_CHECKS: &str = "build\tpass\t2m\thttps://github.com/o/r/actions/runs/1\n";
const FAILED_CHECKS: &str = "build\tfail\t2m\thttps://github.com/o/r/actions/runs/1\n";

fn check_sequence(sequence: &[(&str, i32)]) -> Probe {
    Probe {
        reads: std::sync::Mutex::new(
            sequence
                .iter()
                .map(|(text, code)| (text.to_string(), *code, std::time::Duration::ZERO))
                .collect(),
        ),
        output: PENDING_CHECKS.into(),
        exit_code: 8,
        ..Default::default()
    }
}

async fn watch_with_evidence(probe: &Probe) -> (String, Option<content_addressable::RawContentId>) {
    let _env = crate::process_env::lock();
    let progress = std::sync::OnceLock::new();
    let mut display = ToolDisplay::new(Vec::<u8>::new(), false, 80, 20, false);
    let out = execute_tool_inner(
        &mut display,
        "run_command",
        &serde_json::json!({"command":"gh pr checks 7 --watch"}),
        "/virtual-workspace",
        false,
        20,
        &granted(),
        &mut crate::agentic::NoMcp,
        ToolCollaborators {
            command_probe: Some(probe),
            read_progress: Some(&progress),
            ..Default::default()
        },
        false,
        PromptDisposition::Act,
    )
    .await;
    (
        out,
        *progress
            .get()
            .expect("watch must report whether it produced fresh evidence"),
    )
}

/// #3398: one tool call waits through queued/pending checks, returning only
/// the final table. Tokio's injected clock and the existing Probe replace all I/O.
#[tokio::test(start_paused = true)]
async fn gh_checks_watch_pending_pending_pass_returns_only_final_table() {
    let probe = check_sequence(&[(PENDING_CHECKS, 8), (PENDING_CHECKS, 8), (PASSED_CHECKS, 0)]);
    let (out, evidence) = watch_with_evidence(&probe).await;
    assert_eq!(out, format!("{}\nWaited 60s.", PASSED_CHECKS.trim_end()));
    assert_eq!(
        evidence,
        Some(content_addressable::RawContentId::from_content(
            PASSED_CHECKS.as_bytes()
        ))
    );
    assert_eq!(probe.host.load(Ordering::SeqCst), 3);
    assert_eq!(probe.confined.load(Ordering::SeqCst), 0);
    for (host, argv) in probe.calls.lock().unwrap().iter() {
        assert_eq!(host, "github.com");
        assert_eq!(
            argv,
            &["pr", "checks", "7", "--repo", "github.com/owner/repo"]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn gh_checks_watch_failure_stops_even_with_other_checks_pending() {
    let failed = format!("{FAILED_CHECKS}{PENDING_CHECKS}");
    let probe = check_sequence(&[(PENDING_CHECKS, 8), (&failed, 1)]);
    let (out, evidence) = watch_with_evidence(&probe).await;
    assert_eq!(out, format!("{}\n(exit 1)\nWaited 30s.", failed.trim_end()));
    assert!(evidence.is_some(), "a failed check is new evidence too");
    assert_eq!(probe.host.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn gh_checks_watch_bound_preserves_pending_without_inventing_progress() {
    let probe = check_sequence(&[]);
    let start = tokio::time::Instant::now();
    let (out, evidence) = watch_with_evidence(&probe).await;
    assert_eq!(start.elapsed(), std::time::Duration::from_secs(2400));
    assert_eq!(out, format!("{}\n(exit 8)\nWaited 2400s; some checks are still pending. Run the same command again to keep waiting.", PENDING_CHECKS.trim_end()));
    assert_eq!(evidence, None, "elapsed time alone is not new evidence");
    assert_eq!(probe.host.load(Ordering::SeqCst), 80);
}

#[tokio::test(start_paused = true)]
async fn gh_checks_watch_changed_pending_results_count_as_evidence() {
    let probe = check_sequence(&[("build\tpending\t0\t\nlint\tpending\t0\t\n", 8)]);
    let (out, evidence) = watch_with_evidence(&probe).await;
    assert!(out.contains("still pending"), "{out}");
    assert_eq!(
        evidence,
        Some(content_addressable::RawContentId::from_content(
            PENDING_CHECKS.as_bytes()
        ))
    );
}

#[tokio::test(start_paused = true)]
async fn gh_checks_watch_deadline_also_bounds_an_inflight_read() {
    let probe = check_sequence(&[(PENDING_CHECKS, 8), (PASSED_CHECKS, 0)]);
    probe.reads.lock().unwrap()[1].2 = std::time::Duration::from_secs(3600);
    let start = tokio::time::Instant::now();
    let (out, evidence) = watch_with_evidence(&probe).await;
    assert_eq!(start.elapsed(), std::time::Duration::from_secs(2400));
    assert!(out.contains(PENDING_CHECKS.trim_end()), "{out}");
    assert!(out.contains("still pending"), "{out}");
    assert!(!out.contains("pass"), "{out}");
    assert_eq!(evidence, None);
    assert_eq!(probe.host.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn gh_checks_watch_interrupt_returns_last_read_during_sleep_or_read() {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;
    let _env = crate::process_env::lock();
    for interrupt_after in [12, 42] {
        let probe = check_sequence(&[(PENDING_CHECKS, 8), (PASSED_CHECKS, 0)]);
        probe.reads.lock().unwrap()[1].2 = Duration::from_secs(3600);
        let progress = std::sync::OnceLock::new();
        let cancel = AtomicBool::new(false);
        let mut display = ToolDisplay::new(Vec::<u8>::new(), false, 80, 20, false);
        let args = serde_json::json!({"command":"gh pr checks 7 --watch"});
        let caveats = granted();
        let mut mcp = crate::agentic::NoMcp;
        let start = tokio::time::Instant::now();
        let run = dispatch::execute_tool_with_display_cancellable(
            &mut display,
            "run_command",
            &args,
            "/virtual-workspace",
            false,
            20,
            &caveats,
            &mut mcp,
            ToolCollaborators {
                command_probe: Some(&probe),
                read_progress: Some(&progress),
                ..Default::default()
            },
            false,
            PromptDisposition::Act,
            Some(&cancel),
        );
        let interrupt = async {
            tokio::time::sleep(Duration::from_secs(interrupt_after)).await;
            cancel.store(true, Ordering::Relaxed);
        };
        let (out, ()) = tokio::join!(run, interrupt);
        let out = out
            .unwrap()
            .expect("interrupt preserves the last completed read");
        assert_eq!(
            out,
            format!(
                "{}\n(exit 8)\nWait interrupted; showing the last observed checks.",
                PENDING_CHECKS.trim_end()
            )
        );
        assert!(
            start.elapsed() <= Duration::from_secs(interrupt_after) + Duration::from_millis(15)
        );
        assert_eq!(progress.get(), Some(&None));
        assert_eq!(
            probe.host.load(Ordering::SeqCst),
            if interrupt_after < 30 { 1 } else { 2 }
        );
    }
}

#[tokio::test(start_paused = true)]
async fn gh_checks_watch_reuses_the_same_approval_and_repository() {
    let probe = check_sequence(&[(PENDING_CHECKS, 8), (PASSED_CHECKS, 0)]);
    let mut caveats = granted();
    caveats.net = crate::Scope::none();
    let mut gate = AllowGate {
        net: crate::Scope::All,
        requests: vec![],
    };
    let out = dispatch(
        "gh pr checks 7 --watch --required -R tenant.ghe.com/o/r",
        &caveats,
        &probe,
        &mut gate,
    )
    .await;
    assert!(out.contains("pass"), "{out}");
    assert_eq!(gate.requests, ["tenant.ghe.com", "api.tenant.ghe.com"]);
    for (host, argv) in probe.calls.lock().unwrap().iter() {
        assert_eq!(host, "tenant.ghe.com");
        assert_eq!(
            argv,
            &[
                "pr",
                "checks",
                "7",
                "--required",
                "--repo",
                "tenant.ghe.com/o/r"
            ]
        );
    }
    let probe = check_sequence(&[]);
    let out = dispatch(
        "gh pr checks 7 --watch",
        &caveats,
        &probe,
        &mut Gate::default(),
    )
    .await;
    assert!(out.contains("refused"), "{out}");
    assert_eq!(probe.host.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn gh_checks_plain_output_is_byte_for_byte_unchanged_and_flags_stay_refused() {
    for (text, code) in [(PASSED_CHECKS, 0), (PENDING_CHECKS, 8), (FAILED_CHECKS, 1)] {
        let probe = check_sequence(&[(text, code)]);
        let out = dispatch("gh pr checks 7", &granted(), &probe, &mut Gate::default()).await;
        // Passed and failed tables are unchanged; a pending one gains the
        // one line that says how to wait.
        let suffix = match code {
            0 => String::new(),
            8 => format!("\n{}\n(exit 8)", native_git::gh_read::PENDING_HINT),
            _ => format!("\n(exit {code})"),
        };
        assert_eq!(out, format!("{}{suffix}", text.trim_end()));
        assert_eq!(probe.host.load(Ordering::SeqCst), 1);
    }
    for cmd in [
        "gh pr checks 7 --watch=true",
        "gh pr checks 7 --watch --watch",
        "gh pr checks 7 --interval 1",
        "gh pr checks 7 --fail-fast=true",
        "gh pr checks 7 --watch --json name",
        "gh pr view 7 --watch",
        "gh run watch 7",
    ] {
        let probe = Probe::default();
        let out = dispatch(cmd, &granted(), &probe, &mut Gate::default()).await;
        assert_eq!(
            out,
            if cmd == "gh run watch 7" {
                native_git::gh_read::UNAVAILABLE
            } else {
                "refused: unsupported gh read argument"
            }
        );
        assert_eq!(probe.host.load(Ordering::SeqCst), 0);
        assert_eq!(probe.confined.load(Ordering::SeqCst), 0);
    }
}

/// #3862: without a confirmation channel the original standalone command
/// must fail before staging or contacting GitHub, including in full access.
#[tokio::test]
async fn milestone_edits_need_a_confirmation_channel_in_both_modes() {
    use super::disable_ocap_tests::EnvVar;
    let _env = crate::process_env::lock();
    for bypass in ["0", "1"] {
        let _ocap = EnvVar::set("NEWT_DISABLE_OCAP", bypass);
        assert_eq!(ocap_disabled(), bypass == "1");
        let probe = Probe::default();
        let mut display = ToolDisplay::new(Vec::<u8>::new(), false, 80, 20, false);
        let out = execute_tool_inner(
            &mut display,
            "run_command",
            &serde_json::json!({"command": "gh issue edit 7 11 -m v1"}),
            "/virtual-workspace",
            false,
            20,
            &granted(),
            &mut crate::agentic::NoMcp,
            ToolCollaborators {
                command_probe: Some(&probe),
                ..Default::default()
            },
            false,
            PromptDisposition::Act,
        )
        .await;
        assert!(
            out.contains("refused:") && out.contains("approval"),
            "{out}"
        );
        assert_eq!(probe.host.load(Ordering::SeqCst), 0);
        assert_eq!(probe.confined.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn milestone_edits_use_the_issue_broker_and_never_a_shell() {
    let mut caps = granted();
    caps.exec = crate::Scope::none();
    for (command, hint) in [
        (
            "gh issue edit 1 2 --milestone v0.9.0 2>&1",
            "gh execution authority is required",
        ),
        (
            "gh issue edit 1 2 \\\n  3 4 \\\n  --milestone 'Release 9' --repo owner/repo",
            "gh execution authority is required",
        ),
        ("cd . && gh issue edit 1 -m v1", "standalone"),
        ("gh issue edit 1 --body other", "only --milestone"),
        ("gh issue edit 1 -m v1 | head -1", "standalone"),
        (
            "gh issue edit 1 -m v1 && gh issue edit 2 -m v2",
            "standalone",
        ),
        ("gh issue edit 1 --milestone $(echo v1)", "substitutions"),
        (
            "gh api -X PATCH repos/o/r/issues/1 -F milestone=4",
            "gh issue edit",
        ),
    ] {
        let probe = Probe::default();
        let out = dispatch(command, &caps, &probe, &mut Gate::default()).await;
        assert!(out.contains(hint), "{command}: {out}");
        assert_eq!(probe.host.load(Ordering::SeqCst), 0);
        assert_eq!(probe.confined.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn gh_issue_create_is_routed_to_its_broker_and_never_runs_a_shell_wrapper() {
    for (command, hint) in [
        (
            "gh issue create --title t --body b | tail -5",
            "expected a standalone command",
        ),
        (
            "gh issue create --title t --body \"$(echo data)\"",
            "cannot contain substitutions",
        ),
        (
            "gh issue create --title t --body-file draft.md",
            "supported options are --title, --body and --repo",
        ),
    ] {
        let probe = Probe::default();
        let out = dispatch(command, &granted(), &probe, &mut Gate::default()).await;
        assert!(out.contains(hint), "{command}: {out}");
        assert!(
            out.contains("from the workspace root or its active task worktree"),
            "{out}"
        );
        assert_eq!(probe.host.load(Ordering::SeqCst), 0, "{command}");
        assert_eq!(probe.confined.load(Ordering::SeqCst), 0, "{command}");
    }
}

/// #3756. A standing grant for gh and the service still requires one explicit
/// choice for a personal read. The harness executes only rebuilt arguments.
#[tokio::test]
async fn additional_forge_reads_are_reviewed_once_per_request() {
    use newt_policy::permissions::ChoiceSpec;
    #[derive(Default)]
    struct Operator {
        previews: Vec<String>,
        allow: bool,
    }
    impl PermissionGate for Operator {
        fn ask_dependency_fetch(
            &mut self,
            _: &crate::Caveats,
            _: &PermissionRequest,
        ) -> PermissionDecision {
            PermissionDecision::Deny
        }
        fn ask(&mut self, _: &[PermissionRequest]) -> PermissionDecision {
            PermissionDecision::Deny
        }
        fn ask_question(&mut self, _: &str) -> HumanQuestionOutcome {
            panic!("use a named decision")
        }
        fn ask_choice(&mut self, question: &str, choices: &[ChoiceSpec]) -> HumanQuestionOutcome {
            self.previews.push(question.to_owned());
            assert_eq!(
                choices.iter().map(|c| c.id).collect::<Vec<_>>(),
                ["allow_once", "deny"]
            );
            if self.allow {
                HumanQuestionOutcome::Answer("allow_once".into())
            } else {
                HumanQuestionOutcome::Unavailable
            }
        }
    }
    for (cmd, expected) in [
        ("gh api notifications", vec!["api", "notifications"]),
        (
            "gh search issues --mentions=@me",
            vec!["search", "issues", "--mentions", "@me"],
        ),
        (
            "gh search issues --involves @me --repo org/project -L 4",
            vec![
                "search",
                "issues",
                "--involves",
                "@me",
                "--repo",
                "org/project",
                "--limit",
                "4",
            ],
        ),
        (
            "gh search prs 'is:open reviewed-by:@me'",
            vec!["search", "prs", "is:open reviewed-by:@me"],
        ),
        (
            "gh auth status",
            vec!["auth", "status", "--hostname", "github.com", "--active"],
        ),
    ] {
        let probe = Probe {
            output: "fixture response".into(),
            ..Default::default()
        };
        let mut gate = Operator::default();
        let out = dispatch(cmd, &granted(), &probe, &mut gate).await;
        assert_eq!(gate.previews.len(), 1, "{cmd}: {out}");
        assert!(gate.previews[0].contains("github.com"));
        assert!(gate.previews[0].contains(expected[1]));
        assert!(out.contains("refused"), "{out}");
        assert_eq!(probe.host.load(Ordering::SeqCst), 0);
        gate.allow = true;
        let out = dispatch(cmd, &granted(), &probe, &mut gate).await;
        assert_eq!(gate.previews.len(), 2);
        assert_eq!(probe.host.load(Ordering::SeqCst), 1, "{out}");
        assert_eq!(probe.confined.load(Ordering::SeqCst), 0);
        assert_eq!(probe.calls.lock().unwrap()[0].1, expected);
        if cmd == "gh auth status" {
            assert!(out.contains("authenticated"), "{out}");
            assert!(!out.contains("fixture response"), "{out}");
        } else {
            assert!(out.contains("fixture response"), "{out}");
        }
        gate.allow = false;
        dispatch(cmd, &granted(), &probe, &mut gate).await;
        assert_eq!(gate.previews.len(), 3);
        assert_eq!(probe.host.load(Ordering::SeqCst), 1);
    }
}

/// #3756. Standing network and exec grants cannot replace an interactive
/// decision to disclose an account read to the model.
#[tokio::test]
async fn account_reads_without_a_confirmation_channel_stay_closed() {
    let _env = crate::process_env::lock();
    let probe = Probe::default();
    for command in [
        "gh auth status",
        "gh api notifications",
        "gh search issues --involves @me",
        "gh search prs --mentions @me",
    ] {
        let mut display = ToolDisplay::new(Vec::<u8>::new(), false, 80, 20, false);
        let out = execute_tool_inner(
            &mut display,
            "run_command",
            &serde_json::json!({"command": command}),
            "/virtual-workspace",
            false,
            20,
            &granted(),
            &mut crate::agentic::NoMcp,
            ToolCollaborators {
                command_probe: Some(&probe),
                ..Default::default()
            },
            false,
            PromptDisposition::Act,
        )
        .await;
        assert!(out.contains("did not approve"), "{command}: {out}");
    }
    assert_eq!(probe.host.load(Ordering::SeqCst), 0);
    assert_eq!(probe.confined.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn gh_guidance_lists_all_standalone_reads_and_keeps_unknown_operations_closed() {
    for command in [
        "gh unknown",
        "gh api notifications --method POST",
        "gh search issues --web",
        "gh search prs --limit 5000",
        "gh search issues --involves @me -R otherhost/o/r",
        "gh search issues --mentions @me -R org/repo 'repo:other/project'",
        "gh auth status --show-token",
        "git remote -v && gh auth status 2>&1 | head -20",
    ] {
        let probe = Probe::default();
        let mut gate = Gate::default();
        let out = dispatch(command, &granted(), &probe, &mut gate).await;
        assert!(
            out.contains("ask the operator to share"),
            "{command}: {out}"
        );
        for verb in [
            "issue view",
            "issue list",
            "issue status",
            "pr view",
            "pr list",
            "pr status",
            "pr checks",
            "pr diff",
            "api notifications",
            "search issues",
            "search prs",
            "auth status",
        ] {
            assert!(out.contains(&format!("gh {verb}")), "{command}: {out}");
        }
        assert_eq!(probe.host.load(Ordering::SeqCst), 0);
        assert_eq!(probe.confined.load(Ordering::SeqCst), 0);
        assert!(gate.0.is_empty());
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 07:49 EST | Date: 2026-12-26
