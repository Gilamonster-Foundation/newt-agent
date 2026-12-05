//! Test builds only (#3493): the host shell never reaches a forge. A test whose
//! broker fixture is bypassed (for example because a sibling test turned
//! `NEWT_DISABLE_OCAP` on) would otherwise run the operator's real `gh`, or a real
//! `git push` with the operator's credentials. `gh`, and a `git push` whose
//! destination is not a local path, are refused before any child is spawned.

use super::git_words::{bare_git_invocations, invocation, is_gh, is_git, literal};
use crate::shell_inspect::{inspect_shell, ShellInspection};

thread_local! {
    static OPTED_IN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A test that put an inert `gh` first on `PATH` opts this thread in; dropping
/// the guard opts it back out.
pub(crate) struct OptIn(bool);

impl OptIn {
    pub(crate) fn inert_forge_fixture() -> Self {
        Self(OPTED_IN.with(|cell| cell.replace(true)))
    }
}

impl Drop for OptIn {
    fn drop(&mut self) {
        OPTED_IN.with(|cell| cell.set(self.0));
    }
}

/// Why the host shell refuses `cmd` in a test build, or `None` to let it run.
pub(super) fn refusal(cmd: &str, cwd: &str) -> Option<String> {
    if OPTED_IN.with(std::cell::Cell::get) {
        return None;
    }
    let argvs = invocations(cmd);
    if argvs
        .iter()
        .any(|argv| argv.first().is_some_and(|p| is_gh(p)))
    {
        return Some(format!(
            "test build: the host shell refuses `gh` ({cmd}). No command ran."
        ));
    }
    argvs
        .iter()
        .any(|argv| push_leaves_host(argv, cwd))
        .then(|| {
            format!("test build: the host shell refuses a `git push` to a non-local remote ({cmd}). No command ran.")
        })
}

/// Every argv the source would run, program first; the bare words when the
/// inspector cannot read the source.
fn invocations(cmd: &str) -> Vec<Vec<String>> {
    fn walk(inspection: &ShellInspection, out: &mut Vec<Vec<String>>) {
        for command in &inspection.commands {
            if let Some(program) = &command.program {
                let rest = command.argv.iter().skip(1).cloned();
                out.push(std::iter::once(program.clone()).chain(rest).collect());
            }
            out.extend(
                command
                    .descendant_execs
                    .iter()
                    .map(|exec| exec.argv.clone()),
            );
        }
        for construct in &inspection.constructs {
            if let Some(nested) = construct.inspection.as_deref() {
                walk(nested, out);
            }
        }
    }
    match inspect_shell(cmd) {
        Ok(inspection) => {
            let mut out = Vec::new();
            walk(&inspection, &mut out);
            out
        }
        Err(_) => {
            let mut out = bare_git_invocations(cmd);
            for segment in cmd.split(['|', ';', '&', '\n', '(', ')', '`', '<', '>']) {
                let words: Vec<String> = segment.split_whitespace().map(str::to_string).collect();
                if let Some(at) = words.iter().position(|word| is_gh(word)) {
                    out.push(words[at..].to_vec());
                }
            }
            out
        }
    }
}

fn push_leaves_host(argv: &[String], cwd: &str) -> bool {
    if !argv.first().is_some_and(|p| is_git(p)) {
        return false;
    }
    let Ok((verb, rest, _)) = invocation(argv) else {
        return false;
    };
    if literal(verb).as_deref() != Some("push") {
        return false;
    }
    let destination = rest.iter().find(|word| !word.starts_with('-'));
    let destination = destination.map(|word| literal(word).unwrap_or_else(|| word.clone()));
    let urls = remote_urls(cwd, destination.as_deref());
    match destination {
        // A configured remote name is judged by its URLs; anything else is a URL.
        Some(word) if urls.is_empty() => !is_local(&word),
        _ => urls.iter().any(|url| !is_local(url)),
    }
}

/// The `url`/`pushurl` values of remote `name`, or of every remote when `None`.
fn remote_urls(cwd: &str, name: Option<&str>) -> Vec<String> {
    let Ok(output) = std::process::Command::new("git")
        .args(["config", "--get-regexp", r"^remote\..*url$"])
        .current_dir(cwd)
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(key, _)| {
            name.is_none_or(|name| {
                *key == format!("remote.{name}.url") || *key == format!("remote.{name}.pushurl")
            })
        })
        .map(|(_, url)| url.to_owned())
        .collect()
}

/// A filesystem path or `file://` URL, not `host:path` or `scheme://host`.
fn is_local(url: &str) -> bool {
    let drive = url.as_bytes().get(1) == Some(&b':');
    url.starts_with("file://") || drive || !url.contains(':')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentic::tools::{execute_tool_with_collaborators, ToolCollaborators};
    use crate::agentic::{NoMcp, PromptDisposition};

    fn git(dir: &std::path::Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success());
    }

    async fn run(command: &str, workspace: &std::path::Path) -> String {
        execute_tool_with_collaborators(
            "run_command",
            &serde_json::json!({ "command": command }),
            &workspace.to_string_lossy(),
            false,
            40,
            &newt_policy::caveats::Caveats::top(),
            &mut NoMcp,
            ToolCollaborators::default(),
            false,
            PromptDisposition::Act,
            None,
        )
        .await
        .unwrap()
        .unwrap()
    }

    /// #3493: with the OCAP bypass on, the governed brokers are skipped and these
    /// commands reach the host shell. A test build must refuse them there, before
    /// any child runs, instead of running the operator's `gh` or pushing.
    #[tokio::test]
    async fn bypassed_forge_commands_are_refused_before_the_host_shell_runs() {
        let _bypass = crate::launch_authority::ScopedAuthority::new(false, true);
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q"]);
        git(
            repo.path(),
            &["remote", "add", "origin", "https://example.invalid/o/r.git"],
        );
        for command in [
            "gh pr merge 7",
            "git push origin",
            "git push",
            "if true; then gh api user; fi",
        ] {
            let out = run(command, repo.path()).await;
            assert!(
                out.contains("test build: the host shell refuses"),
                "{command}: {out}"
            );
        }
    }

    #[test]
    fn pushes_to_local_paths_still_run() {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q"]);
        let cwd = repo.path().to_string_lossy();
        assert_eq!(refusal("git push /tmp/bare.git main", &cwd), None);
        assert_eq!(refusal("git push ../bare main", &cwd), None);
        git(repo.path(), &["remote", "add", "origin", "/srv/bare.git"]);
        assert_eq!(refusal("git push origin", &cwd), None);
        assert_eq!(refusal("git push", &cwd), None);
        assert!(refusal("git push git@example.invalid:o/r.git", &cwd).is_some());
    }
}
