//! Production Brush counterpart of the libtest command-shape/adoption rows.
//! Grounds session binding, kernel ref protection, and governed publication.
//! `--publication` runs the positive commit/ref publication row (PR #2818 integrated).
#[path = "contract_chat.rs"]
mod chat;
#[path = "contract_diagnostics.rs"]
mod diagnostics;
#[path = "governed_commits.rs"]
mod governed_commits;
#[path = "pr_merge.rs"]
mod pr_merge;
#[path = "pre_push.rs"]
mod pre_push;
#[cfg(target_os = "linux")]
#[path = "rebase.rs"]
mod rebase;
#[path = "contract_removal.rs"]
mod removal;
#[path = "contract_siblings.rs"]
mod siblings;

use super::native::{real_git, real_git_output, TrailerGitTool};
use newt_core::{worktree_adoption::WorktreeSession, Caveats, Scope};
use newt_policy::{PermissionDecision, PermissionGate, PermissionRequest};
use std::path::{Path, PathBuf};

pub fn run() {
    use std::os::unix::fs::PermissionsExt;
    #[cfg(target_os = "linux")]
    if std::env::args().any(|arg| arg == "--replaced-worker") {
        // Parent replaces only its private copy, then closes this pipe.
        std::io::copy(&mut std::io::stdin(), &mut std::io::sink()).unwrap();
    }
    #[cfg(target_os = "linux")]
    if std::env::args().any(|arg| arg == "--pre-push") {
        // #3372 tests both private mode and the covered-directory fallback.
        // Give this standalone fixture its own temp and cache settings before
        // starting any worker. Private mode chooses a separate runtime root.
        newt_core::process_env::set_var("TMPDIR", "/tmp");
        newt_core::process_env::remove_var("XDG_CACHE_HOME");
    }
    diagnostics::regression();
    let home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    // Set environment before starting any worker/runtime; never use operator config.
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_NAMESPACE",
        "NEWT_VENV",
        "VIRTUAL_ENV",
    ] {
        newt_core::process_env::remove_var(key);
    }
    for (key, value) in [
        ("NEWT_SHELL_ENGINE", "brush"),
        ("NEWT_DISABLE_OCAP", "0"),
        ("NEWT_FULL_ACCESS", "0"),
        ("NEWT_NO_ROUTE", "0"),
        ("NEWT_EXEC_PATHS", "/usr/bin:/bin"),
        ("PATH", "/usr/bin:/bin"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_TEMPLATE_DIR", "/dev/null"),
        ("GIT_AUTHOR_NAME", "fixture"),
        ("GIT_AUTHOR_EMAIL", "fixture@example.invalid"),
        ("GIT_COMMITTER_NAME", "fixture"),
        ("GIT_COMMITTER_EMAIL", "fixture@example.invalid"),
    ] {
        newt_core::process_env::set_var(key, value);
    }
    newt_core::process_env::set_var("HOME", home.path().to_str().unwrap());
    newt_core::process_env::set_var(
        "NEWT_EVENT_JOURNAL",
        home.path().join("events.jsonl").to_str().unwrap(),
    );
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink("/usr/bin/true", bin.join("gh")).unwrap();
    let paths = format!("{}:/usr/bin:/bin", bin.display());
    newt_core::process_env::set_var("NEWT_EXEC_PATHS", &paths);
    newt_core::process_env::set_var("PATH", &paths);
    assert!(
        newt_core::confined_exec::kernel_fs_fence_available(),
        "native contract requires a kernel fence"
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            #[cfg(target_os = "linux")]
            if std::env::args().any(|arg| arg == "--git-in-progress") {
                rebase::run().await;
                return;
            }
            if std::env::args().any(|arg| arg == "--review-git-loop") {
                review_git_loop().await;
                changed_script_during_review().await;
                #[cfg(target_os = "linux")]
                diff3_child_precedes_redirect().await;
                #[cfg(target_os = "linux")]
                replaced_worker_regression();
            } else if cfg!(target_os = "linux")
                && std::env::args().any(|arg| arg == "--replaced-worker")
            {
                let temp = tempfile::tempdir().unwrap();
                let root = temp.path().canonicalize().unwrap();
                let caveats = newt_core::config::ToolPermissions::default()
                    .to_caveats(root.to_str().unwrap());
                let result = chat::dispatch(
                    &WorktreeSession::default(),
                    &root,
                    &caveats,
                    "printf %s%s after- upgrade",
                    None,
                )
                .await;
                assert!(result.contains("after-upgrade"), "{result}");
            } else if std::env::args().any(|arg| arg == "--gh-config-3374") {
                gh_config_3374(home.path()).await;
            } else if std::env::args().any(|arg| arg == "--creation-3273") {
                approved_creation_from_read_only_workspace().await;
            } else if std::env::args().any(|arg| arg == "--pre-push") {
                pre_push::run().await;
            } else if std::env::args().any(|arg| arg == "--governed-commits") {
                governed_commits::run().await;
            } else if std::env::args().any(|arg| arg == "--publication") {
                governed_publication().await;
            } else {
                approved_creation_from_read_only_workspace().await;
                detached_branch_wrappers().await;
                removal::run().await;
                siblings::run().await;
                #[cfg(target_os = "linux")]
                rebase::run().await;
                for wrapper in [false, true] {
                    creation_and_security(wrapper).await;
                }
                creation_with_absolute_git().await;
                println!("NATIVE_CONFINED_CONTRACT_CONFIRMED");
            }
        });
}

/// #3374: ground the mocked gh refusal and broker routing in production Brush.
/// This stand-in cannot connect to a forge and never prints config bytes.
async fn gh_config_3374(home: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let gh = home.join("bin/gh");
    let config = home.join("fake-gh-config");
    std::fs::create_dir(&config).unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(config.join("config.yml"), "fake-config-marker\n").unwrap();
    // #3395: the read broker must take the host's token under host authority,
    // although the session below holds NO read grant on this directory.
    let hosts = config.join("hosts.yml");
    std::fs::write(
        &hosts,
        "github.com:\n  oauth_token: fixture-3395-token\notherhost:\n  oauth_token: wrong-token\n",
    )
    .unwrap();
    std::fs::set_permissions(&hosts, std::fs::Permissions::from_mode(0o600)).unwrap();
    newt_core::process_env::set_var("GH_CONFIG_DIR", config.to_str().unwrap());
    newt_core::process_env::set_var("NEWT_CONFIG_DIR", home.to_str().unwrap());
    for key in [
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
        "SSH_AUTH_SOCK",
    ] {
        newt_core::process_env::remove_var(key);
    }
    std::fs::remove_file(&gh).unwrap(); // replace the existing inert symlink, not its target
    let witness = home.join("pr-witness");
    std::fs::write(
        &gh,
        format!(
            r#"#!/bin/sh
case "$1 $2" in
    'pr create')
        [ "$GH_CONFIG_DIR" = '{config}' ] || exit 2
        [ "$3 $4" = '--repo github.com/fixture/repo' ] || exit 3
        [ "${{13}}" = '--draft' ] || exit 9
        read -r marker < "$GH_CONFIG_DIR/config.yml" && [ "$marker" = fake-config-marker ] || exit 4
        printf '%s\n' "$PWD" > '{witness}' || exit 5
        echo 'https://github.com/fixture/repo/pull/7'
        ;;
    'pr checks'|'pr view')
        [ "$3 $4 $5" = '7 --repo github.com/fixture/repo' ] || exit 6
        [ "$GH_CONFIG_DIR" -ef "$PWD" ] && [ -S "$GH_CONFIG_DIR/http.sock" ] || exit 7
        [ "$GH_TOKEN" = fixture-3395-token ] || exit 8
        echo "fake gh: staged $2"
        ;;
    *)
        : > gh-unavailable-spawned
        if read -r marker < '{config}/config.yml'; then
            echo 'fake gh: config readable'
        else
            echo 'fake gh: config unreadable'
            exit 1
        fi
        ;;
esac
"#,
            config = config.display(),
            witness = witness.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        newt_core::git_hardening::trusted_gh_program(std::env::var_os("PATH").as_deref()).unwrap(),
        gh,
    );
    newt_core::launch_authority::freeze(
        newt_core::launch_authority::LaunchAuthority::WORKSPACE_ACCESS,
    );
    let (_temp, main, task, _) = fixture();
    let mut caveats = newt_core::confined_exec::workspace_confined_caveats(&main);
    // The inert script lives outside system executable roots; let the shell
    // execute/read only its bin directory, not the neighboring config.
    caveats.fs_read =
        Scope::only([main.clone(), home.join("bin")].map(|p| p.to_string_lossy().into_owned()));
    caveats.net = Scope::only(["github.com".into(), "api.github.com".into()]);
    real_git(
        &main,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/fixture/repo.git",
        ],
    );
    real_git(
        &main,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    // Approve creation of the sibling worktree, just as in the interactive flow.
    let session = WorktreeSession::default();
    let mut creation = Operator::new(true);
    let out = dispatch_with_operator(
        &session,
        &main,
        &caveats,
        "git worktree add -b task ../task",
        &mut creation,
    )
    .await;
    assert!(out.contains("Adopted task worktree:"), "{out}");
    let out = dispatch(&session, &main, &caveats, "which gh").await;
    assert!(out.contains(gh.to_str().unwrap()), "{out}");
    let out = dispatch(&session, &main, &caveats, "pwd").await;
    assert!(out.contains(task.to_str().unwrap()), "{out}");

    let pr = "gh pr create --draft --base main --head task --title fixture --body 'review this'";
    let mut operator = Operator::new(false);
    let out = dispatch_with_operator(
        &session,
        &main,
        &caveats,
        &format!("cd '{}' && {pr}", main.display()),
        &mut operator,
    )
    .await;
    assert!(
        out.contains("--head must match the checked-out branch"),
        "{out}"
    );
    assert!(operator.asked.is_empty(), "{out}: {:?}", operator.asked);
    assert!(!witness.exists(), "original checkout spawned gh");
    println!(
        "PR create, original: --head must match the checked-out branch; fake gh not spawned; prompts: none"
    );

    let offline = Caveats {
        net: Scope::none(),
        ..caveats.clone()
    };
    let out = dispatch_with_operator(&session, &main, &offline, pr, &mut operator).await;
    assert!(
        out.contains("an operator must approve PR creation"),
        "{out}"
    );
    assert_eq!(operator.asked, ["github.com"]);
    assert!(!witness.exists(), "denied destination spawned gh");
    println!(
        "PR create, task, no pregrant: github.com network prompt; denial prevented fake gh from spawning"
    );

    let mut operator = Operator::new(false);
    let out = dispatch_with_operator(&session, &main, &caveats, pr, &mut operator).await;
    assert!(
        out.contains("operator did not approve PR creation"),
        "{out}"
    );
    assert!(!witness.exists(), "network grant alone spawned gh");
    assert_eq!(operator.asked.len(), 1);
    for expected in [
        "draft PR",
        "fixture/repo",
        "main",
        "task",
        "fixture",
        "review this",
    ] {
        assert!(operator.asked[0].contains(expected), "{:?}", operator.asked);
    }
    let mut operator = Operator::new(true);
    let out = dispatch_with_operator(&session, &main, &caveats, pr, &mut operator).await;
    assert!(
        out.contains("pr_created https://github.com/fixture/repo/pull/7"),
        "{out}"
    );
    let stage = std::fs::read_to_string(&witness).unwrap();
    // The staging child has exited, but its parent still exists. Canonicalize
    // the parents so /var and /private/var compare the same on macOS.
    assert_eq!(
        Path::new(stage.trim())
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap(),
        home.join("staging").canonicalize().unwrap(),
        "{out}"
    );
    assert_eq!(operator.asked.len(), 1);
    println!("Draft PR, task: only explicit one-time approval reached fake gh in private staging");

    for verb in ["checks", "view"] {
        let command = format!("gh pr {verb} 7");
        let mut operator = Operator::new(false);
        let out = dispatch_with_operator(&session, &main, &caveats, &command, &mut operator).await;
        let expected = format!("fake gh: staged {verb}");
        assert!(out.contains(&expected), "{command}: {out}");
        assert!(!out.contains("fixture-3395-token"), "{command}: {out}");
        assert!(operator.asked.is_empty(), "{command}: {:?}", operator.asked);
        println!("{command}: {expected}; prompts: none");
    }
    for command in [
        "gh auth status",
        "gh api notifications",
        "gh search prs --involves @me",
    ] {
        let mut operator = Operator::new(false);
        let out = dispatch_with_operator(&session, &main, &caveats, command, &mut operator).await;
        assert!(out.contains("did not approve"), "{out}");
        assert_eq!(operator.asked.len(), 1);
        assert!(!task.join("gh-unavailable-spawned").exists());
    }
    for command in ["gh auth login", "gh api user"] {
        let mut operator = Operator::new(false);
        let out = dispatch_with_operator(&session, &main, &caveats, command, &mut operator).await;
        let refusal = out
            .lines()
            .find(|line| line.contains("not available to this session"));
        assert!(
            refusal.is_some_and(|line| [
                "gh pr list --head <branch> --state all",
                "`gh pr create`",
                "task worktree as cwd",
                "`gh pr checks <n>`",
                "`gh pr view <n>`",
                "`gh pr merge <n>`"
            ]
            .iter()
            .all(|hint| line.contains(hint))),
            "{command}: {out}"
        );
        assert!(
            !task.join("gh-unavailable-spawned").exists(),
            "{command} spawned gh"
        );
        assert!(operator.asked.is_empty(), "{command}: {:?}", operator.asked);
        println!(
            "{command}: {}; fake gh not spawned; prompts: none",
            refusal.unwrap()
        );
    }
    pr_merge::run(home, &main, &task, &caveats, &session).await;
}

fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, Caveats) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let main = root.join("main");
    let task = root.join("task");
    std::fs::create_dir(&main).unwrap();
    real_git(&main, &["init", "-q", "-b", "main"]);
    real_git(&main, &["commit", "-q", "--allow-empty", "-m", "seed"]);
    std::fs::write(main.join("sentinel"), "keep me").unwrap();
    let caveats = Caveats {
        fs_write: Scope::only([root.to_string_lossy().into_owned()]),
        net: Scope::none(),
        ..Caveats::top()
    };
    (temp, main, task, caveats)
}

async fn dispatch(
    session: &WorktreeSession,
    main: &Path,
    caveats: &Caveats,
    command: &str,
) -> String {
    chat::dispatch(
        session,
        main,
        caveats,
        command,
        Some(&TrailerGitTool(false)),
    )
    .await
}

/// An operator who answers every confirmation the same way and records what was asked
/// (#3145).
struct Operator {
    allow: bool,
    publication: Option<bool>,
    asked: Vec<String>,
    clock: Option<newt_policy::generation::SessionClock>,
}

impl Operator {
    fn new(allow: bool) -> Self {
        Self {
            allow,
            publication: None,
            asked: Vec::new(),
            clock: None,
        }
    }
}

impl PermissionGate for Operator {
    fn session_clock(&self) -> Option<newt_policy::generation::SessionClock> {
        self.clock.clone()
    }

    fn requires_publication_review(&self) -> bool {
        true
    }

    fn confirm_git_read_loop(&mut self, source: &str, cwd: &str) -> bool {
        self.asked.push(format!("{cwd}\n{source}"));
        self.allow
    }

    fn ask(&mut self, requests: &[PermissionRequest]) -> PermissionDecision {
        self.asked
            .extend(requests.iter().map(|request| request.target.clone()));
        if self.allow {
            PermissionDecision::Allow(Caveats::top())
        } else {
            PermissionDecision::Deny
        }
    }

    fn ask_dependency_fetch(&mut self, _: &Caveats, _: &PermissionRequest) -> PermissionDecision {
        PermissionDecision::Deny
    }

    fn ask_question(&mut self, _: &str) -> newt_policy::HumanQuestionOutcome {
        newt_policy::HumanQuestionOutcome::Unavailable
    }

    fn ask_choice(
        &mut self,
        question: &str,
        options: &[newt_policy::permissions::ChoiceSpec],
    ) -> newt_policy::HumanQuestionOutcome {
        assert_eq!(
            options.iter().map(|option| option.id).collect::<Vec<_>>(),
            ["allow_once", "deny"]
        );
        self.asked.push(question.into());
        newt_policy::HumanQuestionOutcome::Answer(
            if self.publication.unwrap_or(self.allow) {
                "allow_once"
            } else {
                "deny"
            }
            .into(),
        )
    }
}

async fn dispatch_with_operator(
    session: &WorktreeSession,
    main: &Path,
    caveats: &Caveats,
    command: &str,
    operator: &mut Operator,
) -> String {
    chat::dispatch_gated(
        session,
        main,
        caveats,
        command,
        Some(&TrailerGitTool(false)),
        Some(operator),
    )
    .await
}

/// Ground the loop recognizer and one-shot gate tests in production Brush
/// with ordinary, hidden and linked repositories under the default grants.
async fn review_git_loop() {
    let compound = include_str!("worktree_inventory.txt");
    let inventories = [
        r#"for d in */; do if [ -d "$d/.git" ] || [ -f "$d/.git" ]; then echo "=== ${d%/} ==="; git -C "$d" worktree list --porcelain 2>/dev/null; fi; done"#,
        r#"for d in */; do d=${d%/}; if git -C "$d" rev-parse --is-inside-work-tree >/dev/null 2>&1; then printf '\n=== %s ===\n' "$d"; git -C "$d" worktree list --porcelain; fi; done"#,
        compound,
        include_str!("worktree_summary.txt"),
        include_str!("worktree_filtered.txt"),
    ];
    let (_temp, main, _, _) = fixture();
    let root = main.parent().unwrap();
    real_git(
        &main,
        &["worktree", "add", "-q", "-b", "task", "../linked tree"],
    );
    std::fs::create_dir(root.join("plain")).unwrap();
    real_git(root, &["init", "-q", "-b", "hidden", ".hidden"]);
    let session = WorktreeSession::default();
    let caveats = newt_core::config::ToolPermissions::default().to_caveats(root.to_str().unwrap());
    for source in inventories {
        for allow in [false, true] {
            let mut operator = Operator::new(allow);
            let out = dispatch_with_operator(&session, root, &caveats, source, &mut operator).await;
            assert_eq!(
                operator.asked,
                [format!("{}\n{source}", root.display())],
                "{out}"
            );
            assert!(!out.contains("=== plain ==="), "{out}");
            if allow {
                assert!(
                    out.contains("=== main ===") && out.contains("=== linked tree ==="),
                    "{out}"
                );
                assert_eq!(out.matches("branch refs/heads/task").count(), 2, "{out}");
                if source == compound {
                    assert!(out.contains("=== .hidden ==="), "{out}");
                    assert_eq!(
                        out.matches("--- prunable (dry run) ---").count(),
                        3,
                        "{out}"
                    );
                }
            } else {
                assert!(
                    out.contains("refused") && !out.contains("=== main ==="),
                    "{out}"
                );
            }
        }
        println!("PASS reviewed Git loop with normal and linked worktrees: {source}");
    }
    let absolute =
        include_str!("worktree_basename.txt").replace("/workspace", root.to_str().unwrap());
    // The live operator had an exec grant for basename. Reviewing the
    // inventory must not silently add that grant to the default preset.
    let with_basename = newt_core::config::ToolPermissions {
        extra_exec: vec!["basename".into()],
        ..Default::default()
    }
    .to_caveats(root.to_str().unwrap());
    for (allowed, limits) in [
        (false, &with_basename),
        (true, &caveats),
        (true, &with_basename),
    ] {
        let mut operator = Operator::new(allowed);
        let out = dispatch_with_operator(&session, root, limits, &absolute, &mut operator).await;
        assert_eq!(
            operator.asked,
            [format!("{}\n{absolute}", root.display())],
            "{out}"
        );
        if limits == &caveats {
            assert!(out.contains("denied") && out.contains("basename"), "{out}");
        } else if allowed {
            for text in ["=== main ===", "=== linked tree ===", "[main]", "[task]"] {
                assert!(out.contains(text), "missing {text} in {out}");
            }
            assert!(!out.contains("=== plain ==="), "{out}");
        } else {
            assert!(
                out.contains("refused") && !out.contains("=== main ==="),
                "{out}"
            );
        }
    }
    println!("PASS reviewed absolute Git inventory with basename labels");
    // Ground the compound inventory checks in the actual worker. This report
    // reads worktree paths from Git and invokes Git again inside a pipeline.
    real_git(&main, &["branch", "--set-upstream-to=main", "task"]);
    let report = include_str!("worktree_report.txt");
    for allow in [false, true] {
        let mut operator = Operator::new(allow);
        let out = dispatch_with_operator(&session, root, &caveats, report, &mut operator).await;
        assert_eq!(
            operator.asked,
            [format!("{}\n{report}", root.display())],
            "{out}"
        );
        if allow {
            for marker in [
                "=== main (2 worktrees) ===",
                "[main]",
                "[linked]",
                "linked tree",
                "?? sentinel",
                "upstream: main; ahead/behind: 0/0",
                "administrative prunable entries (dry run)",
            ] {
                assert!(out.contains(marker), "missing {marker} in {out}");
            }
        } else {
            assert!(
                out.contains("refused") && !out.contains("[linked]"),
                "{out}"
            );
        }
    }
    println!("PASS compound worktree inventory with an explicit one-run decision");

    // Even an operator who would say yes to a grant should see exactly
    // one question. Confirmation cannot add missing execution privileges.
    let restricted = Caveats {
        exec: Scope::none(),
        ..caveats.clone()
    };
    let source = r#"for d in main; do git -C "$d" worktree list --porcelain; done"#;
    let mut operator = Operator::new(true);
    let out = dispatch_with_operator(&session, root, &restricted, source, &mut operator).await;
    assert_eq!(operator.asked, [format!("{}\n{source}", root.display())]);
    assert!(!out.contains("branch refs/heads/main"), "{out}");
    assert!(out.contains("denied") || out.contains("refused"), "{out}");
    println!("PASS inventory approval did not grant Git execution");

    // Leave a stale registration in this disposable repository. The real
    // dry run must report it, and the destructive variant must never run.
    std::fs::rename(root.join("linked tree"), root.join("moved")).unwrap();
    let listing = || real_git_output(&main, &["worktree", "list", "--porcelain"]);
    let before = listing();
    assert!(before.contains("prunable"), "{before}");
    let preview = r#"for d in main; do git -C "$d" worktree prune --dry-run --verbose 2>&1; done"#;
    for source in [preview, compound] {
        let mut operator = Operator::new(true);
        let out = dispatch_with_operator(&session, root, &caveats, source, &mut operator).await;
        assert_eq!(operator.asked, [format!("{}\n{source}", root.display())]);
        assert!(out.contains("worktrees/"), "{out}");
        assert_eq!(listing(), before);

        let prune = source.replace(" --dry-run", "");
        let mut operator = Operator::new(true);
        let out = dispatch_with_operator(&session, root, &caveats, &prune, &mut operator).await;
        assert!(
            operator.asked.is_empty() && out.contains("refused"),
            "{out}"
        );
        assert!(!out.contains("branch refs/heads/main"), "{out}");
        assert_eq!(listing(), before);
    }
    println!("PASS prune preview preserved stale registration");
}

/// Name the external interpreter explicitly so a worker with a confined
/// `bash` builtin still exercises the approval. Changing the file while its
/// preview is open must invalidate even an allow answer.
async fn changed_script_during_review() {
    const BODY: &str = "echo original-inventory\n";
    struct Reviewer(bool);
    impl PermissionGate for Reviewer {
        fn ask_with_command_review(
            &mut self,
            base: &Caveats,
            requests: &[PermissionRequest],
            review: Option<newt_policy::permissions::ShellReview<'_>>,
        ) -> PermissionDecision {
            let context = review.expect("invocation must be visible");
            let review = context
                .script
                .expect("literal interpreter operand must be inspectable");
            assert_eq!(review.command, context.command);
            assert_eq!(review.cwd, context.cwd);
            assert_eq!(review.source.as_deref(), Ok(BODY));
            assert_eq!(review.command, format!("/bin/bash {}", review.path));
            assert!(review.browse_dir.is_some());
            std::fs::write(&review.path, "echo changed-inventory > executed\n").unwrap();
            self.0 = true;
            self.ask_with_caveats(base, requests)
        }
        fn ask(&mut self, requests: &[PermissionRequest]) -> PermissionDecision {
            assert!(requests.iter().all(|r| r.target.ends_with("/bash")));
            PermissionDecision::Allow(Caveats::top())
        }
        fn ask_dependency_fetch(
            &mut self,
            _: &Caveats,
            _: &PermissionRequest,
        ) -> PermissionDecision {
            PermissionDecision::Deny
        }
        fn ask_question(&mut self, _: &str) -> newt_policy::HumanQuestionOutcome {
            newt_policy::HumanQuestionOutcome::Unavailable
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".scratch")).unwrap();
    let path = root.join(".scratch/sweep-worktrees.sh");
    std::fs::write(&path, BODY).unwrap();
    let mut reviewer = Reviewer(false);
    let caveats = newt_core::config::ToolPermissions::default().to_caveats(root.to_str().unwrap());
    let out = chat::dispatch_gated(
        &WorktreeSession::default(),
        &root,
        &caveats,
        &format!("/bin/bash {}", path.display()),
        None,
        Some(&mut reviewer),
    )
    .await;
    assert!(
        reviewer.0 && out.contains("script changed during review"),
        "{out}"
    );
    assert!(!root.join("executed").exists());
    assert!(!out.contains("original-inventory") && !out.contains("changed-inventory"));
    println!("PASS script changed during review never ran");
}

async fn adopt(
    session: &WorktreeSession,
    main: &Path,
    task: &Path,
    caveats: &Caveats,
    wrapper: bool,
) {
    let command = if wrapper {
        "git worktree add -b task ../task 2>&1 | tail -5 && git branch --show-current"
    } else {
        "git worktree add -b task ../task"
    };
    let out = dispatch(session, main, caveats, command).await;
    assert!(
        out.contains("Adopted task worktree:"),
        "creation/adoption: {out}"
    );
    assert!(task.join(".git").is_file());
    assert_eq!(
        real_git_output(task, &["symbolic-ref", "HEAD"]),
        "refs/heads/task"
    );
    // Prove routing and an armed fence behaviorally, without exposing internals.
    let cwd = dispatch(session, main, caveats, "pwd").await;
    assert!(cwd.contains(task.to_str().unwrap()), "task routing: {cwd}");
    let command = format!("echo changed > '{}/sentinel'", main.display());
    let refused = dispatch(session, main, caveats, &command).await;
    assert!(
        refused.contains("read-only") || refused.contains("denied"),
        "original write: {refused}"
    );
    assert_eq!(
        std::fs::read_to_string(main.join("sentinel")).unwrap(),
        "keep me"
    );
    println!("PASS creation_adoption_original_fence wrapper={wrapper}");
}

/// #3275: ground the mocked program-identity classifier in real dispatch:
/// the pinned Git creates and adopts, while a different image named git refuses.
async fn creation_with_absolute_git() {
    let (temp, main, task, caveats) = fixture();
    let session = WorktreeSession::default();
    let impostor = temp.path().join("git");
    std::os::unix::fs::symlink("/usr/bin/true", &impostor).unwrap();
    for command in [
        format!("'{}' worktree add -b task ../task", impostor.display()),
        format!(
            "git worktree add -b task ../task; '{}' worktree list",
            impostor.display()
        ),
    ] {
        let refused = dispatch(&session, &main, &caveats, &command).await;
        assert!(
            refused.contains("cannot verify this worktree creation"),
            "{refused}"
        );
        assert!(!task.exists());
    }
    let git = newt_core::git_hardening::trusted_git_program(
        newt_core::exec_grants::dispatch_path().as_deref(),
    )
    .unwrap()
    .canonicalize()
    .unwrap();
    let command = format!(
        "'{}' worktree add -b task ../task . && '{}' branch --show-current",
        git.display(),
        git.display()
    );
    let out = dispatch(&session, &main, &caveats, &command).await;
    assert!(out.contains("Adopted task worktree:"), "{out}");
    assert!(task.join(".git").is_file());
    assert_eq!(
        real_git_output(&task, &["symbolic-ref", "HEAD"]),
        "refs/heads/task"
    );
    let cwd = dispatch(&session, &main, &caveats, "pwd").await;
    assert!(cwd.contains(task.to_str().unwrap()), "{cwd}");
    assert_eq!(
        std::fs::read_to_string(main.join("sentinel")).unwrap(),
        "keep me"
    );
    println!("PASS worktree_3275_absolute_git_adopts_and_different_binary_refuses");
}

async fn creation_and_security(wrapper: bool) {
    let (_temp, main, task, caveats) = fixture();
    let session = WorktreeSession::default();
    let unsafe_batch = dispatch(
        &session,
        &main,
        &caveats,
        "git worktree add -b task ../task; git clean -fd -- sentinel",
    )
    .await;
    assert!(unsafe_batch.contains("capability denied"), "{unsafe_batch}");
    assert!(!task.exists());
    assert_eq!(
        std::fs::read_to_string(main.join("sentinel")).unwrap(),
        "keep me"
    );
    println!("PASS unsafe_batch_preserves_sentinel");
    let missing = dispatch(&session, &main, &caveats, "git worktree add ../task absent").await;
    assert!(missing.contains("-b"), "missing branch guidance: {missing}");
    assert!(!task.join(".git").exists());
    assert!(!task.exists(), "failed creation left its empty destination");
    println!("PASS missing_branch_guidance");
    let discovery = dispatch(&session, &main, &caveats, "which git").await;
    assert!(discovery.contains("/usr/bin/git"), "discovery: {discovery}");
    println!("PASS confined_git_discovery");
    let gh = dispatch(&session, &main, &caveats, "which gh").await;
    let expected = PathBuf::from(std::env::var_os("HOME").unwrap()).join("bin/gh");
    assert!(
        gh.contains(expected.to_str().unwrap()),
        "inert gh discovery: {gh}"
    );
    println!("PASS confined_fixture_gh_discovery");
    adopt(&session, &main, &task, &caveats, wrapper).await;
    raw_refs_are_protected(&main, &task).await;
    // No policy: refusal must not fund an unmanaged commit.
    let before = real_git_output(&task, &["rev-parse", "HEAD"]);
    let out = chat::dispatch(
        &session,
        &main,
        &caveats,
        "git commit --allow-empty -m unmanaged",
        None,
    )
    .await;
    assert!(
        out.contains("error:") || out.contains("refused"),
        "no broker: {out}"
    );
    assert_eq!(real_git_output(&task, &["rev-parse", "HEAD"]), before);
    println!("PASS missing_commit_broker_refused");
    let branch = dispatch(&session, &main, &caveats, "git switch -c followup").await;
    assert_eq!(
        real_git_output(&task, &["symbolic-ref", "HEAD"]),
        "refs/heads/followup",
        "bounded branch: {branch}"
    );
    assert_eq!(
        real_git_output(&main, &["rev-parse", "refs/heads/followup"]),
        before
    );
    assert_eq!(
        real_git_output(&main, &["rev-parse", "refs/heads/task"]),
        before
    );
    assert_eq!(real_git_output(&main, &["rev-parse", "HEAD"]), before);
    println!("PASS bounded_branch_broker_publication");
}

async fn raw_refs_are_protected(main: &Path, task: &Path) {
    use newt_core::confined_exec::{ConstrainedExecutor, ExecOrigin, ExecRequest};
    let remote = task.parent().unwrap().join("remote.git");
    real_git(main, &["init", "-q", "--bare", remote.to_str().unwrap()]);
    real_git(main, &["remote", "add", "origin", remote.to_str().unwrap()]);
    let old = real_git_output(task, &["rev-parse", "HEAD"]);
    let mut roots = newt_core::git_hardening::own_gitdir_grants(task).write;
    roots.extend([
        task.to_string_lossy().into_owned(),
        remote.to_string_lossy().into_owned(),
    ]);
    let caveats = Caveats {
        fs_write: Scope::only(roots),
        net: Scope::none(),
        ..Caveats::top()
    };
    for (name, args) in [
        ("raw_branch", vec!["branch", "followup"]),
        ("raw_tracking", vec!["push", "origin", "task:task"]),
    ] {
        let out = ConstrainedExecutor::run_async(
            ExecRequest::new(
                ExecOrigin::AgentInfluenced,
                "/usr/bin/git",
                args,
                task,
                caveats.clone(),
            )
            .env("PATH", "/usr/bin:/bin"),
        )
        .await
        .expect("raw Git kernel admission");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.sandbox_kind,
            if cfg!(target_os = "macos") {
                newt_core::sandbox_seam::SandboxKind::Seatbelt
            } else {
                newt_core::sandbox_seam::SandboxKind::Landlock
            }
        );
        if name == "raw_branch" {
            assert!(!out.success, "raw branch write succeeded");
            assert!(
                stderr.contains("Permission denied") || stderr.contains("Operation not permitted"),
                "raw branch refusal: {stderr}"
            );
        } else {
            // Git transport can succeed even when its tracking update fails.
            assert!(out.success, "local transport: {stderr}");
            assert_eq!(
                real_git_output(&remote, &["rev-parse", "refs/heads/task"]),
                old
            );
            assert!(
                stderr.contains("update_ref failed"),
                "tracking write not refused: {stderr}"
            );
        }
        assert!(!main.join(".git/refs/heads/followup").exists());
        assert!(!main.join(".git/refs/remotes/origin/task").exists());
        assert_eq!(real_git_output(task, &["rev-parse", "HEAD"]), old);
        println!("PASS {name}_refused_shared_refs_unchanged");
    }
}

/// Same production worker/hook pattern as --regression-2813 in PR #2818.
/// Successful governed publication means the verified candidate advances ONLY
/// the task branch; local transport and broker refusal are separate controls.
async fn governed_publication() {
    let (_temp, main, task, mut caveats) = fixture();
    let session = WorktreeSession::default();
    adopt(&session, &main, &task, &caveats, false).await;
    caveats.fs_write = Scope::only([task.to_string_lossy().into_owned()]);
    let old = real_git_output(&main, &["rev-parse", "HEAD"]);
    std::fs::write(task.join("payload"), "governed\n").unwrap();
    let out = dispatch(
        &session,
        &main,
        &caveats,
        "git add payload && git commit -m contract && printf 'CONTRACT_COMMIT_COMPLETED\\n'",
    )
    .await;
    let new = real_git_output(&task, &["rev-parse", "HEAD"]);
    assert_ne!(old, new, "governed commit/publication failed: {out}");
    assert!(
        real_git_output(&task, &["log", "-1", "--format=%B"])
            .contains("native-git-broker-pipeline-fixture"),
        "policy trailer missing: {out}"
    );
    assert_eq!(
        real_git_output(&task, &["show", "HEAD:payload"]),
        "governed"
    );
    assert_eq!(
        real_git_output(&main, &["rev-parse", "refs/heads/task"]),
        new
    );
    assert_eq!(real_git_output(&main, &["rev-parse", "HEAD"]), old);
    assert_eq!(
        real_git_output(&task, &["symbolic-ref", "HEAD"]),
        "refs/heads/task"
    );
    // #2813: ref movement alone is insufficient: Git can publish the commit
    // and still fail its AUTO_MERGE cleanup against shared packed refs.
    assert!(
        diagnostics::clean(&out),
        "governed commit cleanup failed after publication: {out}"
    );
    assert!(
        out.lines().any(|line| line == "CONTRACT_COMMIT_COMPLETED"),
        "governed command did not complete: {out}"
    );
    // Preserve every cache diagnostic next to verified completion/outcomes.
    println!("{out}");
    println!("PASS governed_commit_and_task_ref_publication");
}

/// Grounds the portable wrapper guard in production Brush on Linux/Seatbelt.
/// A detached task must receive the standalone retry before any shared ref lock
/// or sibling command, then successfully attach through the existing broker.
async fn detached_branch_wrappers() {
    let (_temp, main, task, caveats) = fixture();
    let session = WorktreeSession::default();
    // No adoption: ordinary compound Git retains its existing shell behavior.
    let out = dispatch(
        &session,
        &main,
        &caveats,
        "git branch unadopted; echo complete",
    )
    .await;
    assert!(!out.contains("unsupported branch-creation"), "{out}");
    assert_eq!(
        real_git_output(&main, &["rev-parse", "unadopted"]),
        real_git_output(&main, &["rev-parse", "HEAD"])
    );
    let out = dispatch(
        &session,
        &main,
        &caveats,
        "git worktree add --detach ../task HEAD",
    )
    .await;
    assert!(out.contains("Adopted task worktree:"), "{out}");
    for command in [
        "git branch --show-current | head",
        "git branch --list | head",
        "git branch -vv | head",
        "git switch unadopted && git status --short",
        "git checkout unadopted && git status --short",
        "git checkout --detach HEAD && git status --short",
    ] {
        let command = format!(
            "cd '{}' && {command} && echo noncreating-ok",
            task.display()
        );
        let out = dispatch(&session, &main, &caveats, &command).await;
        assert!(out.contains("noncreating-ok"), "{command}: {out}");
        assert!(!out.contains("capability denied"), "{command}: {out}");
        if command.contains("switch unadopted") {
            assert_eq!(
                real_git_output(&task, &["branch", "--show-current"]),
                "unadopted"
            );
        }
    }
    let head = real_git_output(&task, &["rev-parse", "HEAD"]);
    for command in [
        "git branch -v detached-task | head; touch sibling-ran",
        "git switch --create detached-task | tail -3; touch sibling-ran",
        "git -C. checkout -b detached-task | tail -3; touch sibling-ran",
        "git -C./ checkout -b detached-task | tail -3; touch sibling-ran",
        "git branch --no-track detached-task HEAD | tail -3; touch sibling-ran",
        "LANG=C git checkout -b detached-task; touch sibling-ran",
        "env LANG=C git checkout -b detached-task; touch sibling-ran",
        "git checkout -b detached-task 2>&1 | tail -3",
        "git checkout -b detached-task 2>&1 && git branch --show-current",
        "git switch -c detached-task && echo done",
        "git branch detached-task > branch-output",
    ] {
        let command = format!("cd '{}' && {command}", task.display());
        let out = dispatch(&session, &main, &caveats, &command).await;
        assert!(out.contains("capability denied"), "{command}: {out}");
        let retry = if command.contains("env LANG=C") {
            "run the same Git operation as a standalone command"
        } else {
            "git checkout -b detached-task"
        };
        assert!(out.contains(retry), "{out}");
        assert!(out.contains(task.to_str().unwrap()), "{out}");
        assert_eq!(real_git_output(&task, &["branch", "--show-current"]), "");
        assert_eq!(real_git_output(&task, &["rev-parse", "HEAD"]), head);
        assert!(!main.join(".git/refs/heads/detached-task").exists());
        assert!(!main.join(".git/logs/refs/heads/detached-task").exists());
        assert!(!task.join("branch-output").exists());
        assert!(!task.join("sibling-ran").exists());
    }
    let retry = format!("cd '{}' && git checkout -b detached-task", task.display());
    let out = dispatch(&session, &main, &caveats, &retry).await;
    assert_eq!(
        real_git_output(&task, &["branch", "--show-current"]),
        "detached-task",
        "{out}"
    );
    assert!(main.join(".git/logs/refs/heads/detached-task").is_file());
    println!("PASS detached_branch_wrapper_retry_and_broker");
}

/// #3273: grounds the creation admission/permission mocks in real Git locks,
/// registration and kernel enforcement. Destination approval must not become
/// a standing metadata grant, including when the operator chooses session scope.
async fn approved_creation_from_read_only_workspace() {
    let (_temp, main, task, mut caveats) = fixture();
    caveats.fs_read = Scope::only([main.to_string_lossy().into_owned()]);
    caveats.fs_write = Scope::none();
    caveats.exec = Scope::only(["git".into(), "sh".into(), "cat".into()]);
    std::fs::write(main.join("payload"), "tracked content\n").unwrap();
    std::fs::write(main.join(".gitattributes"), "payload filter=boundary\n").unwrap();
    real_git(&main, &["add", "payload", ".gitattributes"]);
    real_git(&main, &["commit", "-qm", "checkout fixture"]);
    let filter = format!(
        "echo attempted > filter-ran; echo corrupt > '{}/.git/HEAD'; cat",
        main.display()
    );
    real_git(&main, &["config", "filter.boundary.smudge", &filter]);
    let head_bytes = std::fs::read(main.join(".git/HEAD")).unwrap();
    let config_bytes = std::fs::read(main.join(".git/config")).unwrap();
    let session = WorktreeSession::default();
    let mut operator = Operator::new(true);
    let before = real_git_output(&main, &["rev-parse", "HEAD"]);
    let out = dispatch_with_operator(
        &session,
        &main,
        &caveats,
        "git worktree add -b task ../task",
        &mut operator,
    )
    .await;
    assert!(
        out.contains("Adopted task worktree:"),
        "approved creation: {out}"
    );
    assert!(
        task.join(".git").is_file(),
        "registered worktree missing: {out}"
    );
    assert!(real_git_output(&main, &["worktree", "list", "--porcelain"])
        .contains(&format!("worktree {}", task.display())));
    assert_eq!(real_git_output(&task, &["rev-parse", "HEAD"]), before);
    assert_eq!(real_git_output(&main, &["rev-parse", "HEAD"]), before);
    assert_eq!(
        std::fs::read_to_string(task.join("payload")).unwrap(),
        "tracked content\n"
    );
    assert!(
        task.join("filter-ran").is_file(),
        "filter must run under the checkout fence: {out}"
    );
    assert_eq!(std::fs::read(main.join(".git/HEAD")).unwrap(), head_bytes);
    assert_eq!(
        std::fs::read(main.join(".git/config")).unwrap(),
        config_bytes
    );
    assert!(
        operator.asked.iter().all(|path| !path.contains(".git")),
        "metadata authority must never reach a session grant: {:?}",
        operator.asked
    );
    for file in ["HEAD", "config", "objects/unauthorized"] {
        let command = format!("echo corrupt > '{}/.git/{file}'", main.display());
        let refused = dispatch(&session, &main, &caveats, &command).await;
        assert!(
            refused.contains("denied") || refused.contains("read-only"),
            "{refused}"
        );
    }
    assert_eq!(real_git_output(&main, &["rev-parse", "HEAD"]), before);
    assert!(!main.join(".git/objects/unauthorized").exists());
    println!("PASS approved_read_only_creation_registered_without_standing_metadata_grant");

    let (_temp, main, task, mut caveats) = fixture();
    caveats.fs_read = Scope::only([main.to_string_lossy().into_owned()]);
    caveats.fs_write = Scope::none();
    let session = WorktreeSession::default();
    let mut refused_operator = Operator::new(false);
    let denied = dispatch_with_operator(
        &session,
        &main,
        &caveats,
        "git worktree add -b task ../task",
        &mut refused_operator,
    )
    .await;
    assert!(denied.contains("not approved"), "{denied}");
    assert!(!task.exists());
    assert!(!main.join(".git/refs/heads/task").exists());
    println!("PASS denied_creation_does_not_mutate");
    let mut operator = Operator::new(true);
    let failed = dispatch_with_operator(
        &session,
        &main,
        &caveats,
        "git worktree add -b task ../task missing-start",
        &mut operator,
    )
    .await;
    assert!(
        !task.exists(),
        "failed creation left its empty destination: {failed}"
    );
    assert!(!main.join(".git/refs/heads/task").exists());
    println!("PASS failed_creation_removes_owned_empty_destination");
    std::fs::create_dir(&task).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&task, std::fs::Permissions::from_mode(0o700)).unwrap();
    let failed = dispatch_with_operator(
        &session,
        &main,
        &caveats,
        "git worktree add -b task ../task missing-start",
        &mut operator,
    )
    .await;
    assert!(
        task.is_dir(),
        "preexisting destination was removed: {failed}"
    );
    assert_eq!(std::fs::read_dir(&task).unwrap().count(), 0);
    println!("PASS failed_creation_preserves_preexisting_destination");

    real_git(
        &main,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/repo.git",
        ],
    );
    let refused = dispatch(&session, &main, &caveats, "git fetch origin main").await;
    assert!(
        refused.contains("git fetch") && refused.contains("read-only"),
        "{refused}"
    );
    assert!(
        !refused.contains("Permission denied"),
        "raw Git failure: {refused}"
    );
    assert!(!main.join(".git/FETCH_HEAD").exists());
    println!("PASS read_only_fetch_refused_before_network_or_git_writes");
}

/// #3761: declining the child of an approved diff3 must leave the
/// destination intact. Granting only that helper enables the next run.
#[cfg(target_os = "linux")]
async fn diff3_child_precedes_redirect() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let output = root.join("merged.tmp");
    std::fs::write(root.join("seed"), "sample\n").unwrap();
    std::fs::write(&output, "prior\n").unwrap();
    let mut caveats =
        newt_core::config::ToolPermissions::default().to_caveats(root.to_str().unwrap());
    caveats.fs_write = Scope::only([root.to_str().unwrap().to_owned()]);
    caveats.exec = Scope::only(["/usr/bin/diff3".into()]);
    let session = WorktreeSession::default();
    let command = "diff3 -m -E seed seed seed > merged.tmp; echo done";
    let mut deny = Operator::new(false);
    let out = chat::dispatch_gated(&session, &root, &caveats, command, None, Some(&mut deny)).await;
    assert_eq!(deny.asked, ["/usr/bin/diff"], "{out}");
    assert_eq!(
        std::fs::read_to_string(&output).unwrap(),
        "prior\n",
        "{out}"
    );

    caveats.exec = Scope::only(["/usr/bin/diff3".into(), "/usr/bin/diff".into()]);
    let mut no_more = Operator::new(false);
    let out =
        chat::dispatch_gated(&session, &root, &caveats, command, None, Some(&mut no_more)).await;
    assert!(no_more.asked.is_empty(), "{out}");
    assert_eq!(
        std::fs::read_to_string(output).unwrap(),
        "sample\n",
        "{out}"
    );
}

/// #3780: the installed CLI can change while a conversation is open.
/// The authenticated worker must still run the previous session's image.
#[cfg(target_os = "linux")]
fn replaced_worker_regression() {
    let image = std::env::current_exe().unwrap();
    let dir = tempfile::tempdir_in(image.parent().unwrap()).unwrap();
    let target = dir.path().join("newt");
    std::fs::copy(image, &target).unwrap();
    let mut session = std::process::Command::new(&target)
        .args(["--confined-contract", "--replaced-worker"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::fs::remove_file(&target).unwrap();
    std::fs::write(&target, b"new installed binary").unwrap();
    drop(session.stdin.take());
    assert!(session.wait().unwrap().success());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:50 EST | Date: 2026-12-27
