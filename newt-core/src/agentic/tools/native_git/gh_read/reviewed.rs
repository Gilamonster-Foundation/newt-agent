//! A single, operator-reviewed account read (#3756). The personal scope is
//! independent of the working copy. A network grant never confirms a read.
use super::{is_gh, repository, PermissionGate, ReadOutcome, UNAVAILABLE};

pub(super) const HOST: &str = "github.com";

pub(super) fn recognizes(kind: &str, verb: &str) -> bool {
    matches!(
        (kind, verb),
        ("api", "notifications" | "/notifications")
            | ("auth", "status")
            | ("search", "issues" | "prs")
    )
}

pub(super) struct Read {
    pub(super) args: Vec<String>,
}

impl Read {
    pub(super) fn confirm(&self, gate: &mut Option<&mut dyn PermissionGate>) -> Result<(), String> {
        // JSON quotes delimit each argument and keep a query on one line.
        let args = serde_json::json!(self.args);
        let preview = format!("Allow one GitHub read on {HOST}? The result will go to the model.\nProgram gh\nArguments {args}");
        if gate
            .as_deref_mut()
            .is_some_and(|g| super::super::gh_merge::confirm(g, &preview))
        {
            Ok(())
        } else {
            Err("the operator did not approve this GitHub read".to_string())
        }
    }

    pub(super) fn summarize(&self, result: &mut ReadOutcome) {
        // No account identifiers or raw status diagnostics in the transcript.
        if self.args[0] == "auth" {
            result.stdout = if result.code == Some(0) {
                format!("gh is authenticated on {HOST}")
            } else {
                format!("gh could not confirm authentication on {HOST}")
            };
        }
    }
}

/// Rebuild only known data operations. No free-form API endpoint, body,
/// method, output file, alias or executable override reaches the staged tool.
pub(super) fn prepare(argv: &[String]) -> Result<Option<Read>, String> {
    let [program, kind, verb, args @ ..] = argv else {
        return Ok(None);
    };
    if !is_gh(program) || !recognizes(kind, verb) {
        return Ok(None);
    }
    // Repository search uses the same origin and host checks as issue list.
    // Personal search filters still request one explicit account read.
    if verb == "issues"
        && !args.iter().any(|word| {
            matches!(
                word.split('=').next(),
                Some("--author" | "--assignee" | "--involves" | "--mentions")
            )
        })
    {
        return Ok(None);
    }
    let args = match kind.as_str() {
        "api" if args.is_empty() => vec!["api".into(), "notifications".into()],
        "auth" if args.is_empty() => vec![
            "auth".into(),
            "status".into(),
            "--hostname".into(),
            HOST.into(),
            "--active".into(),
        ],
        "search" => search(verb, args).ok_or(UNAVAILABLE)?,
        _ => return Err(UNAVAILABLE.into()),
    };
    Ok(Some(Read { args }))
}

fn search(verb: &str, args: &[String]) -> Option<Vec<String>> {
    let mut result = vec!["search".to_owned(), verb.to_owned()];
    let mut seen = std::collections::BTreeSet::new();
    let mut words = args.iter().map(String::as_str);
    if args.iter().map(String::len).sum::<usize>() > 1024 {
        return None;
    }
    while let Some(word) = words.next() {
        if word.is_empty() || word.chars().any(char::is_control) {
            return None;
        }
        if !word.starts_with('-') {
            if verb == "issues" {
                super::arguments::query(word).ok()?;
            }
            result.push(word.to_owned());
            continue;
        }
        let (flag, inline) = word
            .split_once('=')
            .map_or((word, None), |(k, v)| (k, Some(v)));
        let flag = match flag {
            "-L" => "--limit",
            "-R" => "--repo",
            other => other,
        };
        if !seen.insert(flag) {
            return None;
        }
        let value = inline.or_else(|| words.next())?;
        if value.is_empty() || value.starts_with('-') || value.chars().any(char::is_control) {
            return None;
        }
        let ok = match flag {
            "--repo" => value.matches('/').count() == 1 && repository(value).is_ok(),
            "--limit" => value.parse::<usize>().is_ok_and(|n| (1..=100).contains(&n)),
            "--state" => matches!(value, "open" | "closed"),
            "--author" | "--assignee" | "--involves" | "--mentions" => {
                value == "@me"
                    || value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }
            "--json" => value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b','),
            _ => false,
        };
        if !ok {
            return None;
        }
        result.extend([flag.to_owned(), value.to_owned()]);
    }
    Some(result)
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 07:49 EST | Date: 2026-12-26
