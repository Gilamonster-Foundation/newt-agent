//! The supported read grammar. A route selects typed flags. Only the fixed
//! spellings below reach the trusted CLI, never an input command string.
use super::{is_gh, repository, staging};

#[derive(Clone, Copy)]
enum Value {
    Switch,
    Watch,
    FailFast,
    Repo,
    Json,
    Limit,
    State,
    Head,
    Milestone,
    Query,
}

type Flag = (&'static str, &'static str, Value);
const REPO: Flag = ("--repo", "-R", Value::Repo);
const JSON: Flag = ("--json", "", Value::Json);
const LIMIT: Flag = ("--limit", "-L", Value::Limit);
const STATE: Flag = ("--state", "-s", Value::State);
const COMMENTS: Flag = ("--comments", "-c", Value::Switch);

/// Loose routing and strict argument reconstruction consult the same list.
/// In particular, search uses --state and --milestone without short aliases.
fn flags(kind: &str, verb: &str) -> Option<&'static [Flag]> {
    use Value::*;
    Some(match (kind, verb) {
        ("issue" | "pr", "view") => &[REPO, JSON, COMMENTS],
        ("issue", "list") => &[
            REPO,
            JSON,
            LIMIT,
            STATE,
            ("--milestone", "-m", Milestone),
            ("--search", "-S", Query),
        ],
        ("issue", "status") => &[REPO, JSON],
        ("search", "issues") => &[
            REPO,
            JSON,
            LIMIT,
            ("--state", "", State),
            ("--milestone", "", Milestone),
        ],
        ("pr", "list") => &[REPO, JSON, LIMIT, STATE, ("--head", "-H", Head)],
        ("pr", "status") => &[REPO, JSON, ("--conflict-status", "-c", Switch)],
        ("pr", "diff") => &[REPO, ("--name-only", "", Switch), ("--patch", "", Switch)],
        ("pr", "checks") => &[
            REPO,
            JSON,
            ("--required", "", Switch),
            ("--watch", "", Watch),
            ("--fail-fast", "", FailFast),
        ],
        _ => return None,
    })
}

pub(super) fn read_verb(kind: &str, verb: &str) -> bool {
    flags(kind, verb).is_some()
}

// A repo qualifier or an alternative expression could expand the request
// beyond --repo. Accept literal terms and field filters, not the full GitHub
// search language. The operator can select a different repo with -R.
pub(super) fn query(text: &str) -> Result<(), &'static str> {
    let allowed = |word: &str| {
        if let Some(fields) = word.strip_prefix("in:") {
            return fields
                .split(',')
                .all(|f| matches!(f, "title" | "body" | "comments"));
        }
        !matches!(word, "OR" | "AND" | "NOT")
            && word
                .chars()
                .all(|c| c.is_alphanumeric() || "._-/+#@".contains(c))
    };
    if text.trim().is_empty()
        || text.chars().any(char::is_control)
        || !text.split_whitespace().all(allowed)
    {
        return Err("use plain issue search terms or in:title,body,comments and select one repository with --repo");
    }
    Ok(())
}

pub(super) fn arguments(
    argv: &[String],
) -> Result<(Vec<String>, Option<String>, bool), &'static str> {
    use Value::*;
    let [gh, kind, verb, rest @ ..] = argv else {
        return Err("unsupported gh read command");
    };
    let flags = flags(kind, verb)
        .filter(|_| is_gh(gh))
        .ok_or("unsupported gh read command")?;
    let mut result = vec![kind.clone(), verb.clone()];
    let needs_number = matches!(verb.as_str(), "view" | "diff" | "checks");
    let (mut repo, mut number, mut watch) = (None, false, false);
    let mut seen = Vec::new();
    let mut words = rest.iter();
    while let Some(word) = words.next() {
        if !word.starts_with('-') {
            if kind == "search" {
                query(word)?;
            } else if needs_number && word.parse::<u64>().is_ok_and(|n| n > 0) {
                if number {
                    return Err(if kind == "issue" {
                        "gh issue view takes one issue number per call. Use separate calls or `gh issue list --milestone '<title>'` for a release."
                    } else {
                        "expected one pull request number"
                    });
                }
                number = true;
            } else {
                return Err("unsupported gh read argument");
            }
            result.push(word.clone());
            continue;
        }
        let (name, inline) = word
            .split_once('=')
            .map_or((word.as_str(), None), |(f, v)| (f, Some(v)));
        let &(canonical, _, field) = flags
            .iter()
            .find(|&&(long, short, _)| name == long || name == short)
            .ok_or("unsupported gh read argument")?;
        if seen.contains(&canonical) {
            return Err("unsupported gh read argument");
        }
        seen.push(canonical);
        match field {
            Switch | Watch | FailFast if inline.is_some() => {
                return Err("unsupported gh read argument")
            }
            Switch => {
                result.push(canonical.into());
                continue;
            }
            Watch => {
                watch = true;
                continue;
            }
            // The harness watch already returns at the first failure.
            FailFast => continue,
            _ => {}
        }
        let value = inline
            .or_else(|| words.next().map(String::as_str))
            .ok_or("missing gh read flag value")?;
        if value.trim().is_empty() || value.starts_with('-') || value.chars().any(char::is_control)
        {
            return Err("invalid gh read flag value");
        }
        match field {
            Repo => {
                repository(value)?;
                repo = Some(value.into());
                continue;
            }
            Limit if !value.parse::<usize>().is_ok_and(|n| (1..=100).contains(&n)) => {
                return Err("limit must be 1 through 100")
            }
            Head => staging::validate_branch_name(value)
                .map_err(|_| "expected a literal branch name for --head")?,
            State
                if !(matches!(value, "open" | "closed")
                    || (value == "all" && verb == "list")
                    || (value == "merged" && kind == "pr")) =>
            {
                return Err("invalid state")
            }
            Json if !value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b',') =>
            {
                return Err("invalid JSON fields")
            }
            Milestone if value.contains(['"', '\\']) => return Err("invalid milestone title"),
            Query => query(value)?,
            _ => {}
        }
        result.extend([canonical.into(), value.into()]);
    }
    if needs_number && !number {
        return Err("a positive issue or pull request number is required");
    }
    if watch && seen.contains(&"--json") {
        return Err("unsupported gh read argument");
    }
    Ok((result, repo, watch))
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 07:49 EST | Date: 2026-12-26
