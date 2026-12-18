//! #2733: admission tests must not depend on host Git or shell-engine selection.
use super::*;
use crate::agentic::tools::git_fixture::read_caveats;

/// #2733 round 6: injected trust and engine decisions drive the classifier,
/// including the exact CI wrapper. Rejection is an error, never “no creation.”
#[test]
fn worktree_adoption_round6_injected_trust_and_engine_matrix() {
    let (temp, _, _) = crate::worktree_adoption::tests::fixture(false);
    let root = temp.path().join("main");
    for engine in [
        crate::ShellEngine::Brush,
        crate::ShellEngine::Host,
        crate::ShellEngine::SafeSubset,
    ] {
        for trusted in [false, true] {
            for wrapped in [false, true] {
                let source = if wrapped {
                    "pwd; git worktree add ../task -b task 2>&1; echo ready; pwd; git branch --show-current"
                } else {
                    "git worktree add ../task -b task; git branch --show-current"
                };
                let admission = creation_admission(
                    false,
                    "run_command",
                    &serde_json::json!({"command":source}),
                    root.to_str().unwrap(),
                    &read_caveats(&[temp.path()]),
                    engine,
                    |_| {
                        if trusted {
                            Ok(PathBuf::from("/fixture/git"))
                        } else {
                            Err(())
                        }
                    },
                );
                if cfg!(unix) && trusted && (!wrapped || engine != crate::ShellEngine::SafeSubset) {
                    let (_, pinned) = admission.ok().flatten().expect(source);
                    assert!(pinned.contains("/fixture/git"), "{pinned}");
                } else {
                    assert!(
                        admission.is_err(),
                        "must refuse, not erase creation: {source}"
                    );
                }
            }
        }
        let no_creation = creation_admission(
            false,
            "run_command",
            &serde_json::json!({"command":"git branch --show-current"}),
            root.to_str().unwrap(),
            &read_caveats(&[temp.path()]),
            engine,
            |_| panic!("noncreation must not resolve Git for adoption"),
        );
        assert!(no_creation.is_ok_and(|candidate| candidate.is_none()));
    }
}

/// #2733 round 6: ground injected rejection in the real resolver + dispatch.
/// A controlled writable Git image must cause the refusal, naming Git (#3690),
/// before any execution, even though bare branch --show-current is a valid sibling.
#[cfg(unix)]
#[tokio::test]
async fn worktree_adoption_round6_untrusted_host_git_refuses_dispatch() {
    use crate::agentic::tools::disable_ocap_tests::EnvVar;
    use std::os::unix::fs::PermissionsExt;
    let _env = crate::process_env::lock();
    let (temp, _, _) = crate::worktree_adoption::tests::fixture(false);
    let root = temp.path().join("main");
    let bin = temp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let git = bin.join("git");
    std::fs::write(&git, "must never execute").unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o777)).unwrap();
    let _venv = EnvVar::unset("NEWT_VENV");
    let _virtual_env = EnvVar::unset("VIRTUAL_ENV");
    let _paths = EnvVar::set("NEWT_EXEC_PATHS", bin.to_str().unwrap());
    let _engine = EnvVar::set("NEWT_SHELL_ENGINE", "brush");
    let caveats = read_caveats(&[temp.path()]);
    assert!(git_identity::resolve(&caveats).is_err());
    let args = serde_json::json!({"command":"git worktree add ../fresh -b fresh; git branch --show-current"});
    assert!(creation(
        "run_command",
        &args,
        root.to_str().unwrap(),
        &caveats,
        Path::new("/fixture/git")
    )
    .is_ok());
    let session = crate::worktree_adoption::WorktreeSession::default();
    std::fs::write(root.join("sentinel"), "unchanged").unwrap();
    let (text, outcome) =
        super::round2_tests::dispatch(args, &root, &caveats, &session, None).await;
    assert_eq!(outcome, Some(crate::ExecOutcome::Denied), "{text}");
    assert!(text.contains("Git could not be authenticated"), "{text}");
    assert!(session.snapshot().is_none());
    assert!(!temp.path().join("fresh").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("sentinel")).unwrap(),
        "unchanged"
    );
}

/// #2810: a literal bounded stdin display can accompany creation; operands,
/// dynamic evaluation, writes and follow mode cannot certify a read-only batch.
#[test]
fn worktree_2810_tail_shape_is_bounded_and_literal() {
    for tail in ["tail -5", "tail -n 5"] {
        assert!(
            creation_batch_is_read_only_after_add(
                &serde_json::json!({"command":format!("git worktree add -b task ../task 2>&1 | {tail} && git branch --show-current")}),
                crate::ShellEngine::Brush,
                Some(Path::new("/fixture/git"))
            ),
            "{tail}"
        );
    }
    for tail in [
        "tail -f",
        "tail -5 victim",
        "tail -n +5",
        "tail -0",
        "tail -$N",
        "tail -5 > victim",
        "./tail -5",
        "tail $(echo -5)",
        "tail -5 && git clean -fd",
        "tail -5 && git worktree add -b other ../other",
    ] {
        assert!(
            !creation_batch_is_read_only_after_add(
                &serde_json::json!({"command":format!("git worktree add -b task ../task 2>&1 | {tail}")}),
                crate::ShellEngine::Brush,
                Some(Path::new("/fixture/git"))
            ),
            "{tail}"
        );
    }
}

/// #2810: the real resolver must reject a writable PATH replacement, even
/// when its literal argv would be a valid display. No creation may start.
#[cfg(unix)]
#[test]
fn worktree_2810_writable_tail_is_not_a_display_identity() {
    use crate::agentic::tools::disable_ocap_tests::EnvVar;
    use std::os::unix::fs::PermissionsExt;
    let _env = crate::process_env::lock();
    let (temp, _, _) = crate::worktree_adoption::tests::fixture(false);
    let root = temp.path().join("main");
    let bin = temp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let tail = bin.join("tail");
    std::fs::write(&tail, "must never execute").unwrap();
    std::fs::set_permissions(&tail, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _venv = EnvVar::unset("NEWT_VENV");
    let _virtual_env = EnvVar::unset("VIRTUAL_ENV");
    let _paths = EnvVar::set("NEWT_EXEC_PATHS", bin.to_str().unwrap());
    let caveats = Caveats {
        fs_write: crate::Scope::only([temp.path().to_string_lossy().into_owned()]),
        ..Caveats::top()
    };
    let admission = creation_admission(
        false,
        "run_command",
        &serde_json::json!({"command":"git worktree add -b task ../fresh 2>&1 | tail -5 && git branch --show-current"}),
        root.to_str().unwrap(),
        &caveats,
        crate::ShellEngine::Brush,
        |_| Ok(PathBuf::from("/fixture/git")),
    );
    assert!(admission.is_err());
    assert!(!temp.path().join("fresh").exists());
}

/// #2810 round 2: admission must keep tail's stdin attached to the pipeline,
/// not a file or replacement descriptor. Git's own 2>&1 remains supported.
#[cfg(unix)]
#[test]
fn worktree_2810_admission_refuses_tail_input_redirects() {
    use crate::agentic::tools::disable_ocap_tests::EnvVar;
    let _env = crate::process_env::lock();
    let (temp, _, _) = crate::worktree_adoption::tests::fixture(false);
    let root = temp.path().join("main");
    let _venv = EnvVar::unset("NEWT_VENV");
    let _virtual_env = EnvVar::unset("VIRTUAL_ENV");
    let _paths = EnvVar::set("NEWT_EXEC_PATHS", "/usr/bin:/bin");
    let caveats = Caveats {
        fs_write: crate::Scope::only([temp.path().to_string_lossy().into_owned()]),
        ..read_caveats(&[temp.path()])
    };
    let admit = |trim: &str| {
        creation_admission(
            false,
            "run_command",
            &serde_json::json!({"command":format!("git worktree add -b task ../fresh 2>&1 | {trim} && git branch --show-current")}),
            root.to_str().unwrap(),
            &caveats,
            crate::ShellEngine::Brush,
            |_| Ok(PathBuf::from("/fixture/git")),
        )
    };
    // #3722: `head`, with a count or bare, is admitted as `tail` is. A
    // model sends `| head` at least as often, and it used to be refused.
    for trim in ["tail -5", "head -5", "head -n 5", "head", "tail"] {
        assert!(
            admit(trim).is_ok_and(|candidate| candidate.is_some()),
            "{trim}"
        );
    }
    let accepted: Vec<_> = [
        "tail -5 < victim",
        "tail -5 <&3",
        "tail -5 0<&3",
        "head < victim",
        "head -c 5",
        "head victim",
    ]
    .into_iter()
    .filter(|trim| admit(trim).is_ok())
    .collect();
    assert!(accepted.is_empty(), "admitted trim stages: {accepted:?}");
}

/// #2810/#2812 follow-up: admit only fixed read-only Git sibling forms.
#[test]
fn readonly_git_sibling_shapes() {
    for sibling in [
        "git branch --show-current",
        "git rev-parse HEAD",
        "git rev-parse --abbrev-ref HEAD",
        "git rev-parse --show-toplevel",
        "git worktree list",
    ] {
        assert!(
            creation_batch_is_read_only_after_add(
                &serde_json::json!({"command":format!("git worktree add -b task ../task HEAD 2>&1 | tail -5 && {sibling}")}),
                crate::ShellEngine::Brush,
                Some(Path::new("/fixture/git"))
            ),
            "{sibling}"
        );
    }
}

/// #2810/#2812: no config/alias/pager/env surface or sibling redirection may
/// run before the original-checkout fence is armed.
#[test]
fn readonly_git_sibling_negatives() {
    for sibling in [
        "git status",
        "git status --short",
        "git status -s",
        "git status --porcelain",
        "git log --oneline -n 5",
        "git log --oneline -5",
        "git commit -m bad",
        "git checkout -b bad",
        "git branch bad",
        "git st",
        "git -c core.pager=cat branch --show-current",
        "git --exec-path=/tmp branch --show-current",
        "git --paginate log --oneline -5",
        "GIT_PAGER=cat git branch --show-current",
        "env GIT_DIR=/tmp git branch --show-current",
        "git branch --show-current > marker",
        "git branch --show-current < marker",
        "git branch --show-current 2>&1",
        "git branch --show-current <&3",
        "git rev-parse --git-path config",
        "git log --oneline -0",
        "git log --oneline -n +5",
        "git log --oneline -n $N",
        "git log --oneline -5 --output=marker",
        "git log --oneline -5 --format=%x00",
        "git worktree list --porcelain",
    ] {
        assert!(
            !creation_batch_is_read_only_after_add(
                &serde_json::json!({"command":format!("git worktree add -b task ../task && {sibling}")}),
                crate::ShellEngine::Brush,
                Some(Path::new("/fixture/git"))
            ),
            "{sibling}"
        );
    }
}

/// #2810/#2812: dots in cwd/destination/prose are not the start operand. Every
/// admitted sibling must use the injected trusted Git, with pagers/locks off.
#[test]
fn readonly_git_pins_siblings_and_only_normalizes_dot_start() {
    for start in [
        ".",
        "'.'",
        "\".\"",
        "HEAD",
        "main",
        "0123456789012345678901234567890123456789abcd",
    ] {
        let source = format!(
            "git -C . worktree add -b task ../task {start} 2>&1 && git branch --show-current"
        );
        let pinned =
            git_identity::pin(&source, Path::new("/trusted tool/git"), &Caveats::top()).unwrap();
        let start = if [".", "'.'", "\".\""].contains(&start) {
            "HEAD"
        } else {
            start
        };
        assert_eq!(pinned, format!("'/trusted tool/git' -C . worktree add -b task ../task {start} 2>&1 && '/trusted tool/git' --no-pager --no-optional-locks branch --show-current"));
    }
    for source in [
        "git worktree add -b task .",
        "git worktree add -b task ../task && echo '.'",
    ] {
        let pinned =
            git_identity::pin(source, Path::new("/trusted tool/git"), &Caveats::top()).unwrap();
        assert!(!pinned.contains("HEAD"), "{pinned}");
    }
}

/// #2810/#2812: only creation's stderr-to-stdout duplication is admitted.
#[test]
fn readonly_git_redirect_boundary() {
    for redirect in ["< marker", "<&3", "1>&2", "2>&3", "> marker", "<<< text"] {
        let args = serde_json::json!({"command":format!("git worktree add -b task ../task {redirect} && git branch --show-current")});
        assert!(
            !creation_batch_is_read_only_after_add(
                &args,
                crate::ShellEngine::Brush,
                Some(Path::new("/fixture/git"))
            ),
            "{redirect}"
        );
    }
}

#[cfg(target_os = "linux")]
#[path = "worktree_readonly_config.rs"]
mod hostile_config;

/// #3690: a refusal names its cause. A repository nested under the session's
/// own is a different repository, and no other form of the command fixes that,
/// so its text must not send the model back to the standalone form.
#[cfg(unix)]
#[test]
fn worktree_3690_admission_names_why_it_refused() {
    let (temp, _, _) = crate::worktree_adoption::tests::fixture(false);
    let root = temp.path().join("main");
    let nested = root.join("nested/.git");
    std::fs::create_dir_all(nested.join("objects")).unwrap();
    std::fs::write(nested.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(temp.path().join("held/.git")).unwrap();
    let admit = |workspace: &Path, command: &str, trusted: bool| {
        creation_admission(
            false,
            "run_command",
            &serde_json::json!({"command": command}),
            workspace.to_str().unwrap(),
            &read_caveats(&[temp.path()]),
            crate::ShellEngine::Brush,
            |_| trusted.then(|| PathBuf::from("/fixture/git")).ok_or(()),
        )
        .err()
    };
    use Unverified::{Batch, Destination, Git, OtherRepository};
    for (command, trusted, cause) in [
        (
            "git -C nested worktree add -b t ../../fresh",
            true,
            OtherRepository,
        ),
        (
            "cd nested && git worktree add -b t ../../fresh",
            true,
            OtherRepository,
        ),
        ("git worktree add -b t ../held", true, Destination),
        ("git worktree add -b t ../fresh && touch f", true, Batch),
        ("git worktree add -b t ../fresh", false, Git),
    ] {
        assert_eq!(admit(&root, command, trusted), Some(cause), "{command}");
    }
    // A session started above the repository has no original of its own.
    let above = admit(temp.path(), "git -C main worktree add -b t ../fresh", true);
    assert_eq!(above, Some(OtherRepository));
    assert_eq!(admit(&root, "git worktree add -b t ../fresh", true), None);

    let advice = "standalone literal command";
    assert!(Batch.refusal(false).contains(advice));
    for cause in [Git, OtherRepository, Destination] {
        let text = cause.refusal(false);
        assert!(text.starts_with(&Batch.refusal(false)[..55]), "{text}");
        assert!(!text.contains(advice), "{text}");
    }
}
