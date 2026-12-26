//! Operator-approved issue changes at the task worktree's GitHub origin.
pub(in crate::agentic::tools) mod milestones;
use super::{broker_available, ensure_net_granted, gh_merge, publication_stage};
use super::{Caveats, GovernedCommand, Path, PermissionGate};
use crate::git_staging::{self as staging, HeldRoots, TrustContext, TrustedTools};
use crate::worktree_adoption::WorktreeSession;
use crate::ExecOutcome;
use reqwest::{header, redirect, Client, Request};
use serde::Deserialize;
use std::time::Duration;

const USAGE: &str =
    "Use standalone `gh issue create --title '<title>' --body '<body>'` from the workspace root or its active task worktree.";
const UNCONFIRMED: &str = "Issue creation is unconfirmed. Check the repository before retrying.";

struct IssueDraft {
    title: String,
    body: String,
    requested_repo: Option<String>,
}

impl IssueDraft {
    fn parse(source: &str) -> Result<Self, &'static str> {
        let argv = GovernedCommand::parse_standalone(source)?.argv;
        let [program, kind, verb, args @ ..] = argv.as_slice() else {
            return Err("expected gh issue create");
        };
        if program != "gh" || kind != "issue" || verb != "create" {
            return Err("expected gh issue create");
        }

        let (mut title, mut body, mut requested_repo) = (None, None, None);
        let mut args = args.iter().map(String::as_str);
        while let Some(word) = args.next() {
            let (flag, inline) = word
                .split_once('=')
                .map_or((word, None), |(flag, value)| (flag, Some(value)));
            let slot = match flag {
                "--title" | "-t" => &mut title,
                "--body" | "-b" => &mut body,
                "--repo" | "-R" => &mut requested_repo,
                _ => return Err("supported options are --title, --body and --repo"),
            };
            if slot.is_some() {
                return Err("duplicate gh issue create option");
            }
            let value = inline.or_else(|| {
                args.next().filter(|word| {
                    !matches!(*word, "--title" | "-t" | "--body" | "-b" | "--repo" | "-R")
                })
            });
            *slot = Some(value.ok_or("gh issue create option is missing a value")?);
        }

        let title = title
            .filter(|value| !value.trim().is_empty())
            .ok_or("--title must be nonempty")?;
        let body = body.ok_or("--body is required (use --body='' for an empty body)")?;
        if title.chars().any(char::is_control)
            || body
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return Err("issue text contains unsupported control characters");
        }
        Ok(Self {
            title: title.to_owned(),
            body: body.to_owned(),
            requested_repo: requested_repo.map(str::to_owned),
        })
    }

    fn preview(&self, repo: &str) -> String {
        // Indented Markdown code blocks render issue text literally on both
        // plain-terminal and rich confirmation surfaces.
        let body = self
            .body
            .split('\n')
            .map(|line| format!("    | {line}"))
            .collect::<Vec<_>>();
        format!(
            "Create one GitHub issue in {repo}?\n\nTitle\n\n    {}\n\nBody\n\n{}",
            self.title,
            body.join("\n")
        )
    }

    fn request(&self, client: &Client, repo: &str) -> Result<Request, Failure> {
        client
            .post(format!("https://api.github.com/repos/{repo}/issues"))
            .header(header::USER_AGENT, "newt-agent")
            .header(header::ACCEPT, "application/vnd.github+json")
            .json(&serde_json::json!({"title": self.title, "body": self.body}))
            .build()
            .map_err(|_| {
                (
                    "could not build the GitHub issue request",
                    ExecOutcome::Unavailable,
                )
            })
    }
}

#[derive(Deserialize)]
struct IssueReceipt {
    number: u64,
    html_url: String,
}

impl IssueReceipt {
    fn verify(bytes: &[u8], repo: &str) -> Option<Self> {
        let receipt: Self = serde_json::from_slice(bytes).ok()?;
        let expected = format!("https://github.com/{repo}/issues/{}", receipt.number);
        (receipt.number != 0 && receipt.html_url.eq_ignore_ascii_case(&expected)).then_some(receipt)
    }
}

type Failure = (&'static str, ExecOutcome);

fn repository(origin: &str, requested_repo: Option<&str>) -> Result<String, &'static str> {
    let (owner, name) = crate::git_hardening::github_owner_repo(origin)
        .filter(|(owner, name)| {
            owner
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                && !matches!(name.as_str(), "." | "..")
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        })
        .ok_or("the task must have a valid github.com origin")?;
    let repo = format!("{owner}/{name}");
    if let Some(requested) = requested_repo {
        let requested = requested.strip_prefix("github.com/").unwrap_or(requested);
        if !repo.eq_ignore_ascii_case(requested) {
            return Err("--repo must match the task worktree's GitHub origin");
        }
    }
    Ok(repo)
}

fn authorize(
    workspace: &Path,
    cwd: &Path,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    session: Option<&WorktreeSession>,
    requested: Option<&str>,
    action: &str,
) -> Result<String, Failure> {
    if !super::exec_granted(caveats, gate, "gh") {
        return Err(("gh execution authority is required", ExecOutcome::Denied));
    }
    broker_available(caveats).map_err(|_| {
        (
            "governed gh staging is unavailable",
            ExecOutcome::Unavailable,
        )
    })?;
    let wrong_cwd = (
        "editing issues requires the workspace root or its active task worktree",
        ExecOutcome::Denied,
    );
    let task = match session
        .map(|session| session.task_root(workspace))
        .transpose()
    {
        Ok(Some(Some(task))) => task,
        Ok(_) => workspace.canonicalize().map_err(|_| wrong_cwd)?,
        Err(_) => return Err(wrong_cwd),
    };
    if cwd.canonicalize().as_deref().ok() != Some(task.as_path()) {
        return Err(wrong_cwd);
    }
    let denied = (
        "could not read the task's GitHub origin",
        ExecOutcome::Denied,
    );
    let held = HeldRoots::bind(&caveats.fs_read).map_err(|_| denied)?;
    let (root, common, _) = staging::discover_worktree(&task, &held).map_err(|_| denied)?;
    if root != task {
        return Err(wrong_cwd);
    }
    let origin = staging::literal_remote_url(&common, "origin", &held).map_err(|_| denied)?;
    let repo = repository(&origin, requested).map_err(|reason| (reason, ExecOutcome::Denied))?;
    for host in ["github.com", "api.github.com"] {
        ensure_net_granted(caveats, gate, host, action)
            .map_err(|_| ("GitHub network access is required", ExecOutcome::Denied))?;
    }
    Ok(repo)
}

async fn issue_authorization(caveats: &Caveats) -> Result<header::HeaderValue, Failure> {
    let unavailable = (
        "trusted gh staging is unavailable",
        ExecOutcome::Unavailable,
    );
    let tools = TrustContext::bind(&caveats.fs_write)
        .and_then(TrustedTools::authenticate)
        .map_err(|_| unavailable)?;
    let stage = publication_stage(&tools).map_err(|_| unavailable)?;
    github_authorization(&tools, stage.path()).await
}

pub(in crate::agentic::tools) async fn execute(
    source: &str,
    workspace: &Path,
    cwd: &Path,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    session: Option<&WorktreeSession>,
) -> (String, ExecOutcome) {
    let draft = match IssueDraft::parse(source) {
        Ok(draft) => draft,
        Err(reason) => return (format!("refused: {reason}. {USAGE}"), ExecOutcome::Denied),
    };
    let result = async {
        let repo = authorize(
            workspace,
            cwd,
            caveats,
            gate,
            session,
            draft.requested_repo.as_deref(),
            "create one issue in the task repository",
        )?;
        publish(
            &draft,
            &repo,
            |question| {
                gate.as_deref_mut()
                    .is_some_and(|gate| gh_merge::confirm(gate, question))
            },
            async |client, mut request: Request| {
                request
                    .headers_mut()
                    .insert(header::AUTHORIZATION, issue_authorization(caveats).await?);
                send_issue(&client, request).await
            },
        )
        .await
    }
    .await;
    match result {
        Ok(receipt) => (
            format!("issue_created #{} {}", receipt.number, receipt.html_url),
            ExecOutcome::Passed,
        ),
        Err((reason, ExecOutcome::Denied)) => (format!("refused: {reason}"), ExecOutcome::Denied),
        Err((reason, ExecOutcome::Unavailable)) => {
            (format!("unavailable: {reason}"), ExecOutcome::Unavailable)
        }
        Err((reason, outcome)) => (format!("failed: {reason}. {UNCONFIRMED}"), outcome),
    }
}

async fn github_authorization(
    tools: &TrustedTools,
    cwd: &Path,
) -> Result<header::HeaderValue, Failure> {
    let unavailable = (
        "no credential available to trusted gh for github.com",
        ExecOutcome::Unavailable,
    );
    let token = super::gh_read::github_token(tools, cwd)
        .await
        .ok_or(unavailable)?;
    let mut authorization =
        header::HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| unavailable)?;
    authorization.set_sensitive(true);
    Ok(authorization)
}

async fn send_issue(client: &Client, request: Request) -> Result<Vec<u8>, Failure> {
    const LIMIT: usize = 1024 * 1024;
    fn transport_error(error: reqwest::Error) -> Failure {
        if error.is_timeout() {
            ("forge request deadline expired", ExecOutcome::TimedOut)
        } else {
            (
                "could not complete the GitHub issue request",
                ExecOutcome::Failed,
            )
        }
    }

    let creating = request.method() == reqwest::Method::POST;
    let mut response = client.execute(request).await.map_err(transport_error)?;
    if creating && response.status() != reqwest::StatusCode::CREATED {
        return Err(("GitHub did not confirm issue creation", ExecOutcome::Failed));
    }
    if !creating && response.status() != reqwest::StatusCode::OK {
        return Err((
            "GitHub did not confirm the issue request",
            ExecOutcome::Failed,
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if bytes.len() + chunk.len() > LIMIT {
            return Err((
                "GitHub issue response exceeds the size limit",
                ExecOutcome::Failed,
            ));
        }
        bytes.extend(chunk);
    }
    Ok(bytes)
}

fn issue_client() -> Result<Client, Failure> {
    Client::builder()
        .redirect(redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| {
            (
                "could not configure the GitHub issue transport",
                ExecOutcome::Unavailable,
            )
        })
}

async fn publish(
    draft: &IssueDraft,
    repo: &str,
    confirm: impl FnOnce(&str) -> bool,
    send: impl AsyncFnOnce(Client, Request) -> Result<Vec<u8>, Failure>,
) -> Result<IssueReceipt, Failure> {
    if !confirm(&draft.preview(repo)) {
        return Err((
            "operator did not approve issue creation",
            ExecOutcome::Denied,
        ));
    }
    let client = issue_client()?;
    let request = draft.request(&client, repo)?;
    let bytes = send(client, request).await?;
    IssueReceipt::verify(&bytes, repo).ok_or((
        "GitHub did not return a valid issue receipt",
        ExecOutcome::Failed,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "git@github.com:Owner/Repo.git";
    const RECEIPT: &[u8] = br#"{"number":47,"html_url":"https://github.com/Owner/Repo/issues/47"}"#;

    #[test]
    fn issue_create_accepts_only_literal_standalone_issue_text() {
        let draft = IssueDraft::parse(
            "gh issue create -R github.com/owner/repo --title='An issue' --body '- list\n@file $literal'",
        ).unwrap();
        assert_eq!(
            repository(ORIGIN, draft.requested_repo.as_deref()),
            Ok("Owner/Repo".into())
        );
        assert_eq!(draft.title, "An issue");
        assert_eq!(draft.body, "- list\n@file $literal");

        for suffix in [
            "--body missing --body duplicate",
            "--body \"$HOME\"",
            "--body \"$(cat file)\"",
            "--body='abc' --body-file doc.md",
            "--body='abc' --label bug",
            "--body='abc' 2>&1",
            "--body='abc' | tail -5",
            "--body='abc'; echo done",
        ] {
            let source = format!("gh issue create --title 'An issue' {suffix}");
            assert!(IssueDraft::parse(&source).is_err(), "{source}");
        }
        assert!(IssueDraft::parse("GH_HOST=other gh issue create --title t --body b").is_err());
        assert!(IssueDraft::parse("gh issue create --title t --body=''").is_ok());
    }

    #[test]
    fn issue_create_rejects_other_repositories_and_ambiguous_remote_paths() {
        let draft = IssueDraft::parse("gh issue create --title t --body b").unwrap();
        for origin in [
            "https://not-github.example/Owner/Repo",
            "https://github.com/Owner/Repo/more",
            "https://github.com/Owner/..",
            "https://github.com/Owner/Repo%2Fmore",
            "https://github.com/Owner/Repo?x=y",
        ] {
            assert!(
                repository(origin, draft.requested_repo.as_deref()).is_err(),
                "{origin}"
            );
        }
        for other in ["Owner/Other", "ghe.example/Owner/Repo"] {
            let draft =
                IssueDraft::parse(&format!("gh issue create --title t --body b -R {other}"))
                    .unwrap();
            assert!(
                repository(ORIGIN, draft.requested_repo.as_deref()).is_err(),
                "{other}"
            );
        }
    }

    #[tokio::test]
    async fn issue_create_approval_binds_the_preview_to_one_request() {
        let draft = IssueDraft::parse("gh issue create --title 'Fix it' --body '@file\nNext line'")
            .unwrap();
        let receipt = publish(
            &draft,
            "Owner/Repo",
            |question| {
                assert!(question.contains("Owner/Repo"));
                assert!(question
                    .contains("Title\n\n    Fix it\n\nBody\n\n    | @file\n    | Next line"));
                true
            },
            async |_, request: Request| {
                assert_eq!(request.method(), reqwest::Method::POST);
                assert_eq!(
                    request.url().as_str(),
                    "https://api.github.com/repos/Owner/Repo/issues"
                );
                let body: serde_json::Value =
                    serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
                assert_eq!(
                    body,
                    serde_json::json!({"title": "Fix it", "body": "@file\nNext line"})
                );
                Ok(RECEIPT.to_vec())
            },
        )
        .await
        .unwrap();
        assert_eq!(receipt.number, 47);
        assert_eq!(receipt.html_url, "https://github.com/Owner/Repo/issues/47");

        let denied = publish(
            &draft,
            "Owner/Repo",
            |_| false,
            async |_, _| {
                panic!("denial must not invoke the forge");
            },
        )
        .await
        .err();
        assert_eq!(
            denied,
            Some((
                "operator did not approve issue creation",
                ExecOutcome::Denied
            ))
        );
    }

    #[tokio::test]
    async fn issue_create_preserves_timeout_and_rejects_unbound_receipts() {
        let draft = IssueDraft::parse("gh issue create --title t --body b").unwrap();
        let timeout = ("forge request deadline expired", ExecOutcome::TimedOut);
        let result = publish(&draft, "Owner/Repo", |_| true, async |_, _| Err(timeout)).await;
        assert_eq!(result.err(), Some(timeout));
        for receipt in [
            br#"{"number":0,"html_url":"https://github.com/Owner/Repo/issues/0"}"#.as_slice(),
            br#"{"number":47,"html_url":"https://github.com/Other/Repo/issues/47"}"#,
            br#"{"number":48,"html_url":"https://github.com/Owner/Repo/issues/47"}"#,
            br#"{"number":47,"html_url":"https://github.com/Owner/Repo/pull/47"}"#,
            br#"{"number":47,"html_url":"https://github.com/Owner/Repo/issues/47?extra"}"#,
        ] {
            assert!(IssueReceipt::verify(receipt, "Owner/Repo").is_none());
        }
    }

    #[tokio::test]
    async fn issue_create_transport_does_not_follow_a_post_redirect() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(line, "POST /issues HTTP/1.1\r\n");
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            stream.write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /other-repository/issues\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            drop(stream);
            assert!(
                tokio::time::timeout(Duration::from_millis(150), listener.accept())
                    .await
                    .is_err()
            );
        };
        let client = issue_client().unwrap();
        let request = client
            .post(format!("http://{address}/issues"))
            .build()
            .unwrap();
        let (result, ()) = tokio::join!(send_issue(&client, request), server);
        assert_eq!(
            result.err(),
            Some(("GitHub did not confirm issue creation", ExecOutcome::Failed))
        );
    }
}
