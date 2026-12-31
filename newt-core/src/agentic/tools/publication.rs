//! Select governed publication before any broker construction or preflight.
use crate::agentic::display::ToolPresentation;
use std::sync::Once;

const BYPASS_NOTICE: &str = "governed publication bypassed (OCAP disabled)";

tokio::task_local! {
    // Only the attribution lines cross the host-shell boundary. No signing
    // capability or broker confirmation is available in this mode.
    static HOST_BYLINE: Vec<String>;
}

pub(super) async fn with_host_credit<F: std::future::Future>(
    source: &str,
    governed: bool,
    policy: Option<&dyn agent_toolchain::native_git::CommitPolicy>,
    dispatch: F,
) -> F::Output {
    let lines = if !governed
        && policy.is_some()
        && super::git_words::git_verb_in(source, &["commit"]).is_some()
    {
        crate::commit_review::Expected::from_policy(policy).lines
    } else {
        Vec::new()
    };
    HOST_BYLINE.scope(lines, dispatch).await
}

/// Leave the shell source, committer, signing and repository hooks to host
/// Git. Author defaults respect explicit authors and Git's amend semantics.
/// Git 2.54+ also accepts additive hooks via configuration. Attach one to
/// Git's assembled message so pipes, -F and --amend use the same byline.
pub(super) fn host_credit_env() -> Vec<(String, String)> {
    HOST_BYLINE
        .try_with(|lines| {
            if lines.is_empty() {
                return Vec::new();
            }
            let count = match std::env::var_os("GIT_CONFIG_COUNT") {
                None => 0,
                Some(s) => match s.to_str().and_then(|s| s.parse::<u32>().ok()) {
                    Some(n) if n < i32::MAX as u32 => n as usize,
                    _ => return Vec::new(),
                },
            };
            let (name, email) = crate::AgentIdentity::resolve()
                .unwrap_or_default()
                .sandbox_author();
            let hook = byline_hook(lines);
            crate::git_hardening::git_config_env(
                count,
                &[
                    ("author.name", &name),
                    ("author.email", &email),
                    ("hook.newt-byline.event", "prepare-commit-msg"),
                    ("hook.newt-byline.command", &hook),
                ],
            )
        })
        .unwrap_or_default()
}

fn byline_hook(lines: &[String]) -> String {
    // Git appends the hook arguments. A blank message must still abort the
    // commit. Keep existing co-authors, including across a no-edit amend.
    // A literal message may start with an issue number. Never treat that
    // as an editor comment or fill in a blank editor template.
    let mut hook = String::from(
        r#"newt_commit_byline () {
    case "$2" in message|commit) ;; *) return 0 ;; esac
    test -n "$(git stripspace < "$1")" || return 0
    git interpret-trailers --in-place --no-divider --where=end --if-missing=add"#,
    );
    for line in lines {
        // Explicit options beat a repository's per-key replacement policy.
        if crate::attribution::is_newt_provenance(line) {
            hook.push_str(" --if-exists=replace");
        } else {
            hook.push_str(" --if-exists=addIfDifferent");
        }
        hook.push_str(" --trailer ");
        hook.push_str(&newt_mcp_config::mcp::shell_quote_arg(line));
    }
    hook.push_str(r#" -- "$1"; }; newt_commit_byline"#);
    hook
}

pub(in crate::agentic::tools) fn governed(
    source: &str,
    bypass: bool,
    presentation: &mut dyn ToolPresentation,
) -> bool {
    // Launch authority is process-scoped and frozen; disclose its publication
    // consequence once per process, independently of tool-output folding.
    static NOTICE: Once = Once::new();
    route(source, bypass, &NOTICE, presentation)
}

fn route(
    source: &str,
    bypass: bool,
    notice: &Once,
    presentation: &mut dyn ToolPresentation,
) -> bool {
    // An issue milestone batch always belongs to the review broker.
    if bypass && super::git_words::needs_issue_edit_broker(source) {
        return true;
    }
    if bypass
        && (super::git_words::needs_commit_broker(source)
            || super::git_words::commit_in_an_uninspectable_source(source)
            || super::git_words::needs_push_broker(source)
            || super::git_words::needs_pr_create_broker(source)
            || super::git_words::needs_pr_merge_broker(source)
            || super::git_words::needs_issue_create_broker(source))
    {
        notice.call_once(|| presentation.preview(BYPASS_NOTICE, 0));
    }
    !bypass
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Notices(Vec<String>);
    impl ToolPresentation for Notices {
        fn preview(&mut self, text: &str, _: usize) {
            self.0.push(text.into());
        }
        fn document(&mut self, _: &str) {}
        fn override_result(&mut self, _: String) {}
    }

    /// #2765: portable route selection skips ordinary publication brokers in
    /// explicit bypass mode, and emits one notice across commit, push and PR.
    #[test]
    fn publication_2765_routing_and_notice_are_portable() {
        let once = Once::new();
        let mut display = Notices::default();
        assert!(!route("git status", true, &once, &mut display));
        assert!(display.0.is_empty());
        for source in [
            "git commit -m fix",
            "git push -u origin HEAD",
            "gh pr create --title fix --body fix",
            "gh pr merge 7",
            "gh issue create --title fix --body fix",
            "git.exe commit -m fix",
            "git.exe push origin HEAD",
            "gh.exe pr create --title fix",
            "git add file && git commit -m fix && git push",
        ] {
            assert!(route(source, false, &Once::new(), &mut Notices::default()));
            assert!(!route(source, true, &once, &mut display), "{source}");
        }
        assert_eq!(display.0, [BYPASS_NOTICE]);
    }

    /// #3862: ordinary publication settings cannot waive a batch review.
    #[test]
    fn milestone_edits_require_review_in_both_publication_modes() {
        let mut notices = Notices::default();
        for bypass in [false, true] {
            assert!(route(
                "gh issue edit 7 11 --milestone v1",
                bypass,
                &Once::new(),
                &mut notices
            ));
        }
        assert!(notices.0.is_empty());
    }

    /// #2765: ground the portable decision in actual host Git commit and push
    /// to a local bare remote. No signing policy/broker is installed. Also
    /// prove PR-create dispatch with a local gh stub, never a forge request.
    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "real Git and host shell; selected explicitly by Linux CI"]
    async fn publication_2765_plain_git_dispatch() {
        use crate::agentic::tools::tests::git_shell_grant::hermetic_git;
        use crate::agentic::tools::{
            disable_ocap_tests::{env_lock, EnvVar},
            ToolCollaborators,
        };
        use std::os::unix::fs::PermissionsExt;
        let _lock = env_lock().await;
        let _bypass = EnvVar::set("NEWT_DISABLE_OCAP", "1");
        let _full = EnvVar::set("NEWT_FULL_ACCESS", "1");
        let _venv = EnvVar::unset("NEWT_VENV");
        let _virtual_env = EnvVar::unset("VIRTUAL_ENV");
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let remote = temp.path().join("remote.git");
        let bin = temp.path().join("bin");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&bin).unwrap();
        let gh = bin.join("gh");
        std::fs::write(&gh, "#!/bin/sh\nprintf '%s\\n' \"$*\" > gh-args\n").unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _paths = EnvVar::set("NEWT_EXEC_PATHS", bin.to_str().unwrap());
        // The `gh` first on PATH is the inert recorder above.
        let _inert_gh = crate::agentic::tools::forge_guard::OptIn::inert_forge_fixture();
        for args in [
            vec!["init", "-q", "-b", "topic"],
            vec!["init", "--bare", "-q", remote.to_str().unwrap()],
        ] {
            assert!(hermetic_git(&root, temp.path())
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let _git_env = [
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_AUTHOR_NAME", "fixture"),
            ("GIT_AUTHOR_EMAIL", "fixture@example.invalid"),
            ("GIT_COMMITTER_NAME", "fixture"),
            ("GIT_COMMITTER_EMAIL", "fixture@example.invalid"),
        ]
        .map(|(k, v)| EnvVar::set(k, v));
        let _git_redirects = [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
            "GIT_NAMESPACE",
        ]
        .map(EnvVar::unset);
        let git = "/usr/bin/git";
        let commands = [
            format!("{git} -c commit.gpgsign=false commit --allow-empty -m fixture"),
            format!("{git} push '{}' HEAD:refs/heads/topic", remote.display()),
            "gh pr create --title fixture --body fixture".into(),
        ];
        let mut display = Notices::default();
        for command in commands {
            let outcome = std::sync::OnceLock::new();
            let receipt = std::sync::OnceLock::new();
            let text = crate::agentic::tools::execute_tool_inner(
                &mut display,
                "run_command",
                &serde_json::json!({"command":command}),
                root.to_str().unwrap(),
                false,
                40,
                &crate::Caveats::top(),
                &mut crate::agentic::NoMcp,
                ToolCollaborators {
                    execution: Some(&outcome),
                    governed_pr: Some(&receipt),
                    ..Default::default()
                },
                false,
                crate::agentic::PromptDisposition::Act,
            )
            .await;
            assert_eq!(
                outcome.get(),
                Some(&crate::ExecOutcome::Passed),
                "{command}: {text}"
            );
            assert!(
                !text.contains("refused") && !text.contains("capability denied"),
                "{text}"
            );
            assert!(
                receipt.get().is_none(),
                "plain gh must not mint a governed receipt"
            );
        }
        let oid = |path: &std::path::Path| {
            let out = hermetic_git(path, temp.path())
                .args(["rev-parse", "refs/heads/topic"])
                .output()
                .unwrap();
            assert!(out.status.success());
            out.stdout
        };
        assert_eq!(oid(&root), oid(&remote));
        assert_eq!(
            std::fs::read_to_string(root.join("gh-args")).unwrap(),
            "pr create --title fixture --body fixture\n"
        );
        assert_eq!(
            display
                .0
                .iter()
                .filter(|s| s.as_str() == BYPASS_NOTICE)
                .count(),
            1
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 07:28 EST | Date: 2026-12-26
