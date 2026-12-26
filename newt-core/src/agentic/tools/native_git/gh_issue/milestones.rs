//! A single review binds the exact before/after list. Only issue milestones
//! can change, and a partially applied batch is never replayed automatically.
use super::*;
use reqwest::Method;
use serde_json::Value;
use std::fmt::Write as _;

#[cfg(test)]
mod tests;

pub(in crate::agentic::tools::native_git) const USAGE: &str =
    "Use standalone `gh issue edit <number> [<number> ...] --milestone '<title>'` from the workspace root or its active task worktree.";
const INVALID: Failure = (
    "GitHub returned an invalid milestone or issue",
    ExecOutcome::Failed,
);
const STALE: Failure = (
    "the milestone preview changed. Review a fresh request",
    ExecOutcome::Denied,
);
const LIMIT: usize = 100;

struct Draft {
    issues: Vec<u64>,
    title: String,
    repo: Option<String>,
}

impl Draft {
    fn parse(source: &str) -> Result<Self, &'static str> {
        let cmd = GovernedCommand::parse_batch(source)?;
        let mut args = cmd.argv.iter().map(String::as_str);
        if !args.by_ref().take(3).eq(["gh", "issue", "edit"]) {
            return Err("expected gh issue edit");
        }
        let (mut issues, mut title, mut repo) = (Vec::new(), None, None);
        while let Some(word) = args.next() {
            if !word.starts_with('-') {
                let number = word
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0 && n.to_string() == word)
                    .ok_or("specify literal positive issue numbers")?;
                if issues.len() >= LIMIT || issues.contains(&number) {
                    return Err("specify at most 100 distinct issue numbers");
                }
                issues.push(number);
                continue;
            }
            let (flag, inline) = word
                .split_once('=')
                .map_or((word, None), |(key, value)| (key, Some(value)));
            let slot = match flag {
                "--milestone" | "-m" => &mut title,
                "--repo" | "-R" => &mut repo,
                _ => return Err("only --milestone and an optional --repo are supported"),
            };
            if slot.is_some() {
                return Err("duplicate gh issue edit option");
            }
            let value = inline
                .or_else(|| args.next())
                .filter(|s| !s.starts_with('-') && safe_title(s))
                .ok_or("a literal nonempty milestone title or repository is required")?;
            *slot = Some(value.to_owned());
        }
        if issues.is_empty() {
            return Err("at least one issue number is required");
        }
        Ok(Self {
            issues,
            title: title.ok_or("--milestone is required")?,
            repo,
        })
    }
}

fn safe_title(s: &str) -> bool {
    !s.trim().is_empty() && s.trim() == s && s.len() <= 1024 && !s.chars().any(char::is_control)
}

#[derive(Debug, PartialEq, Eq)]
struct Milestone {
    id: u64,
    number: u64,
    title: String,
}

impl Milestone {
    fn read(value: &Value, repo: &str) -> Result<Self, Failure> {
        let number = value["number"].as_u64().filter(|n| *n > 0).ok_or(INVALID)?;
        let title = value["title"]
            .as_str()
            .filter(|s| safe_title(s))
            .ok_or(INVALID)?;
        let expected = format!("https://github.com/{repo}/milestone/{number}");
        if !value["html_url"]
            .as_str()
            .is_some_and(|url| url.eq_ignore_ascii_case(&expected))
        {
            return Err(INVALID);
        }
        Ok(Self {
            id: github_id(value)?,
            number,
            title: title.to_owned(),
        })
    }

    fn label(&self) -> String {
        // Debug quoting keeps invisible direction changes and quotes explicit.
        format!("{:?} (#{})", self.title, self.number)
    }
}

fn github_id(value: &Value) -> Result<u64, Failure> {
    value["id"].as_u64().filter(|id| *id > 0).ok_or(INVALID)
}

#[derive(PartialEq, Eq)]
struct Assignment {
    id: u64,
    milestone: Option<Milestone>,
}

struct Forge<'a, F> {
    repo: &'a str,
    client: &'a Client,
    send: F,
}

impl<F: AsyncFnMut(Request) -> Result<Vec<u8>, Failure>> Forge<'_, F> {
    async fn request(&mut self, path: &str, assign: Option<u64>) -> Result<Value, Failure> {
        let url = format!("https://api.github.com/repos/{}/{path}", self.repo);
        let call = match assign {
            Some(number) => self
                .client
                .request(Method::PATCH, url)
                .json(&serde_json::json!({"milestone": number})),
            None => self.client.get(url),
        };
        let request = call
            .header(header::USER_AGENT, "newt-agent")
            .header(header::ACCEPT, "application/vnd.github+json")
            .build()
            .map_err(|_| INVALID)?;
        serde_json::from_slice(&(self.send)(request).await?).map_err(|_| INVALID)
    }

    async fn target(&mut self, title: &str) -> Result<Milestone, Failure> {
        let mut found = None;
        for page in 1..=10 {
            let path = format!("milestones?state=open&per_page=100&page={page}");
            let list = self.request(&path, None).await?;
            let items = list
                .as_array()
                .filter(|items| items.len() <= 100)
                .ok_or(INVALID)?;
            for value in items {
                if value["title"] == title {
                    if found.is_some() || value["state"] != "open" {
                        return Err(INVALID);
                    }
                    found = Some(Milestone::read(value, self.repo)?);
                }
            }
            if items.len() < 100 {
                return found.ok_or((
                    "no open milestone with that exact title",
                    ExecOutcome::Denied,
                ));
            }
        }
        Err((
            "too many milestones to verify the target",
            ExecOutcome::Denied,
        ))
    }

    async fn issue(&mut self, number: u64, assign: Option<u64>) -> Result<Assignment, Failure> {
        let value = self.request(&format!("issues/{number}"), assign).await?;
        let expected = format!("https://github.com/{}/issues/{number}", self.repo);
        if value["number"].as_u64() != Some(number)
            || value.get("pull_request").is_some()
            || !value["html_url"]
                .as_str()
                .is_some_and(|url| url.eq_ignore_ascii_case(&expected))
        {
            return Err(INVALID);
        }
        let milestone = match value.get("milestone").ok_or(INVALID)? {
            Value::Null => None,
            value => Some(Milestone::read(value, self.repo)?),
        };
        Ok(Assignment {
            id: github_id(&value)?,
            milestone,
        })
    }

    async fn recheck(
        &mut self,
        target: &Milestone,
        reviewed: &[(u64, Assignment)],
    ) -> Result<(), Failure> {
        let fresh = self
            .request(&format!("milestones/{}", target.number), None)
            .await?;
        if fresh["state"] != "open" || Milestone::read(&fresh, self.repo)? != *target {
            return Err(STALE);
        }
        for (number, before) in reviewed {
            if self.issue(*number, None).await? != *before {
                return Err(STALE);
            }
        }
        Ok(())
    }

    async fn assign(
        &mut self,
        number: u64,
        before: &Assignment,
        target: &Milestone,
        report: &mut String,
    ) -> Result<(), Failure> {
        let matches = |row: Assignment| {
            if row.id == before.id && row.milestone.as_ref() == Some(target) {
                Ok(())
            } else {
                Err(INVALID)
            }
        };
        // A timeout can follow a successful write. Read back once even if
        // the response was lost, and never retry a mutation automatically.
        let sent = self
            .issue(number, Some(target.number))
            .await
            .and_then(matches);
        let observed = self.issue(number, None).await.and_then(matches);
        match (sent, observed) {
            (Ok(()), Ok(())) => {
                let _ = writeln!(report, "#{number} assigned to {}", target.label());
                Ok(())
            }
            (Err(failure), Ok(())) => {
                let _ = writeln!(
                    report,
                    "#{number} verified by readback only at {}",
                    target.label()
                );
                Err(failure)
            }
            (_, Err(failure)) => {
                let _ = writeln!(
                    report,
                    "#{number} unconfirmed. Check GitHub before retrying."
                );
                Err(failure)
            }
        }
    }

    async fn apply(
        &mut self,
        draft: Draft,
        confirm: impl FnOnce(&str) -> bool,
        report: &mut String,
    ) -> Result<(), Failure> {
        let target = self.target(&draft.title).await?;
        let listed = draft.issues.len();
        let mut rows = String::new();
        let mut reviewed = Vec::with_capacity(listed);
        let mut unchanged = String::new();
        let mut changes = 0;
        for number in draft.issues {
            let before = self.issue(number, None).await?;
            let current = before
                .milestone
                .as_ref()
                .map_or_else(|| "none".into(), Milestone::label);
            let skip = before.milestone.as_ref() == Some(&target);
            let note = if skip { " (unchanged)" } else { "" };
            let _ = writeln!(
                rows,
                "    #{number}    {current} -> {}{note}",
                target.label()
            );
            if skip {
                let _ = writeln!(unchanged, "#{number} unchanged at {}", target.label());
            } else {
                changes += 1;
            }
            reviewed.push((number, before));
        }
        if changes == 0 {
            report.push_str(&unchanged);
            return Ok(());
        }
        let preview = format!(
            "Change issue milestones in {}?\n\n    Issue    Current -> Proposed    ({listed} listed, {} to change)\n{rows}",
            self.repo, changes
        );
        if !confirm(&preview) {
            return Err((
                "operator did not approve the milestone changes",
                ExecOutcome::Denied,
            ));
        }

        // Include skipped rows in the decision snapshot. Once writes
        // start, refresh each remaining assignment before changing it.
        self.recheck(&target, &reviewed).await?;
        report.push_str(&unchanged);
        reviewed.retain(|(_, row)| row.milestone.as_ref() != Some(&target));
        let mut failure = None;
        for (index, (number, before)) in reviewed.iter().enumerate() {
            if index > 0 && failure.is_none() {
                failure = self.recheck(&target, &reviewed[index..=index]).await.err();
            }
            if failure.is_some() {
                let _ = writeln!(report, "#{number} not attempted");
            } else {
                failure = self.assign(*number, before, &target, report).await.err();
            }
        }
        if let Some(failure) = failure {
            return Err(failure);
        }
        Ok(())
    }
}

pub(in crate::agentic::tools) async fn execute(
    source: &str,
    workspace: &Path,
    cwd: &Path,
    caveats: &Caveats,
    gate: &mut Option<&mut dyn PermissionGate>,
    session: Option<&WorktreeSession>,
) -> (String, ExecOutcome) {
    let draft = match Draft::parse(source) {
        Ok(draft) => draft,
        Err(reason) => return (format!("refused: {reason}. {USAGE}"), ExecOutcome::Denied),
    };
    if gate.is_none() {
        return (
            "refused: milestone changes need explicit approval. Retry in an interactive session. No writes.".into(),
            ExecOutcome::Denied,
        );
    }
    let mut report = String::new();
    let result = async {
        let repo = authorize(
            workspace,
            cwd,
            caveats,
            gate,
            session,
            draft.repo.as_deref(),
            "review and assign milestones to the listed issues",
        )?;
        let client = issue_client()?;
        let authorization = issue_authorization(caveats).await?;
        let mut forge = Forge {
            repo: &repo,
            client: &client,
            send: async |mut request: Request| {
                request
                    .headers_mut()
                    .insert(header::AUTHORIZATION, authorization.clone());
                send_issue(&client, request).await
            },
        };
        forge
            .apply(
                draft,
                |preview| {
                    gate.as_deref_mut()
                        .is_some_and(|gate| gh_merge::confirm(gate, preview))
                },
                &mut report,
            )
            .await
    }
    .await;
    match result {
        Ok(()) => (report, ExecOutcome::Passed),
        Err((reason, outcome)) => {
            let label = match outcome {
                ExecOutcome::Denied => "refused",
                ExecOutcome::Unavailable => "unavailable",
                _ => "failed",
            };
            (format!("{report}{label}: {reason}"), outcome)
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 07:28 EST | Date: 2026-12-26
