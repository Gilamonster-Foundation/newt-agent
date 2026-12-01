//! #2561: fingerprint tool-failure output so a stale wrong-path probe does not
//! count as progress toward resolving a build. The loop calls these from
//! `WorkflowRuntimeState::record_observation` to decide whether a failed tool
//! result is *fresh* evidence or just the same failed attempt repeating.

/// Top-level gate: a missing / unwritable / undeletable path on the very first
/// line is a real tool failure, but a repeated wrong-path probe is not progress,
/// so it fingerprints to `None` (no fresh evidence). Otherwise fall through to
/// the rustc-style (`error[...]` + `-->`) and `edit_file` miss detectors.
pub(super) fn workflow_error_fingerprint(result: &str) -> Option<String> {
    // #2561: missing, unwritable, or undeletable paths are real tool failures,
    // but a new wrong-path probe is not progress toward resolving a build.
    if result.lines().next().is_some_and(|first| {
        first.starts_with("error: reading ")
            || first.starts_with("error: writing ")
            || first.starts_with("error: deleting ")
    }) {
        return None;
    }
    build_error_fingerprint(result).or_else(|| edit_miss_fingerprint(result))
}

/// Rustc-style `error[...]` followed by a `--> path:line` location line.
/// Collects up to three `"<location> <error>"` spans (empty location ⇒ bare
/// error), capped and joined; no matched location ⇒ the lone pending error,
/// truncated.
pub(super) fn build_error_fingerprint(result: &str) -> Option<String> {
    let mut pending_error: Option<String> = None;
    let mut fingerprints = Vec::new();
    for line in result.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("error[") || trimmed.starts_with("error:") {
            pending_error = Some(normalize_error_line(trimmed));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("-->") {
            if let Some(error) = pending_error.take() {
                let location = rest
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_start_matches("./");
                if location.is_empty() {
                    fingerprints.push(error);
                } else {
                    fingerprints.push(format!("{location} {error}"));
                }
                if fingerprints.len() >= 3 {
                    break;
                }
            }
        }
    }
    if fingerprints.is_empty() {
        pending_error.map(|e| e.chars().take(240).collect())
    } else {
        Some(fingerprints.join(" | ").chars().take(500).collect())
    }
}

/// The `edit_file` "old_string not found" miss: the model's patch target does
/// not exist in the file, so the edit silently failed. The first line naming
/// the miss is fingerprinted so a repeat probe is not fresh evidence.
pub(super) fn edit_miss_fingerprint(result: &str) -> Option<String> {
    let lc = result.to_ascii_lowercase();
    if !(lc.contains("old_string")
        && (lc.contains("not found")
            || lc.contains("old string not found")
            || lc.contains("matches 0")
            || lc.contains("no match")))
    {
        return None;
    }
    let line = result
        .lines()
        .find(|line| {
            let l = line.to_ascii_lowercase();
            l.contains("old_string")
                && (l.contains("not found") || l.contains("matches 0") || l.contains("no match"))
        })
        .unwrap_or("edit_file old_string not found");
    Some(format!("edit_file {}", normalize_error_line(line)))
}

/// Collapse whitespace to single spaces and strip backticks, capping at 240
/// characters. Rustc diagnostic lines carry trailing backtick-quoted spans that
/// would otherwise fingerprint the exact source location.
pub(super) fn normalize_error_line(line: &str) -> String {
    let mut out = String::new();
    let mut in_ws = false;
    for c in line.chars() {
        if c.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else if c != '`' {
            out.push(c);
            in_ws = false;
        }
    }
    out.chars().take(240).collect()
}
