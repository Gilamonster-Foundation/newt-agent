//! Secret redaction: replace credential-looking strings with `[REDACTED]`.
//!
//! Moved out of `agentic::compress` (#3140) so the policy layer can use it
//! without the compactor.

use std::sync::OnceLock;

/// `(pattern, replacement)` table for [`redact_secrets`]. Deliberately small
/// and high-precision: each row matches a *credential value shape*, not
/// prose about credentials — "the api key is in the keychain" must pass.
const REDACTION_TABLE: &[(&str, &str)] = &[
    // Private key blocks (redact even when the END line was truncated away).
    (
        r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
        "[REDACTED]",
    ),
    // OpenAI-style secret keys.
    (r"\bsk-[A-Za-z0-9_-]{20,}", "[REDACTED]"),
    // GitHub tokens (classic + fine-grained).
    (r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}", "[REDACTED]"),
    (r"\bgithub_pat_[A-Za-z0-9_]{20,}", "[REDACTED]"),
    // AWS access key ids.
    (r"\bAKIA[0-9A-Z]{16}\b", "[REDACTED]"),
    // JWTs (`eyJ` = base64 of `{"`).
    (
        r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}",
        "[REDACTED]",
    ),
    // HTTP bearer credentials. The value class has no spaces, so prose like
    // "bearer of good news" never reaches the 20-char floor.
    (
        r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{20,}",
        "Bearer [REDACTED]",
    ),
    // Generic credential assignment: a secret-ish key, `=`/`:`, and a
    // value of 8+ non-space chars. The key list is closed (no bare
    // "token"/"key") so token-budget talk passes. The optional quote after
    // the key matches the JSON-quoted shape (`"api_key": "…"`) — the native
    // form tool-call args take in this pipeline's summarizer input (F6).
    (
        r#"(?i)\b(api[_-]?key|secret[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret|password|passwd)\b["']?\s*[:=]\s*["']?[^\s"']{8,}["']?"#,
        "${1}=[REDACTED]",
    ),
];

fn redaction_patterns() -> &'static Vec<(regex::Regex, &'static str)> {
    static PATTERNS: OnceLock<Vec<(regex::Regex, &'static str)>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        REDACTION_TABLE
            .iter()
            .map(|(pat, rep)| {
                (
                    regex::Regex::new(pat).expect("redaction pattern must compile"),
                    *rep,
                )
            })
            .collect()
    })
}

/// Replace credential-looking strings with `[REDACTED]`. Applied to ALL
/// summarizer input — the summarizer LLM may ignore prompt instructions and
/// echo secrets back verbatim, and summaries persist for the conversation.
pub fn redact_secrets(input: &str) -> String {
    let mut out = input.to_string();
    for (re, rep) in redaction_patterns() {
        if re.is_match(&out) {
            out = re.replace_all(&out, *rep).into_owned();
        }
    }
    // Then the by-VALUE session disclosure filter (registered secrets, every
    // encoding + chunk-split), so the observation / compaction / spill memory
    // paths that funnel through here cannot carry a KNOWN secret into model
    // context — not just the shape-matched patterns above. Identity when no
    // session filter is installed (the guard is set per driven turn).
    crate::ocap::redact_session_ingress(&out)
}

/// What else must not leave the machine in a status update (#3547): network
/// addresses, internal host names and a user's home path. Applied on top of
/// [`redact_secrets`] to anything an `ask` runbook tool would send outward.
/// Over-redacting a public host name is the safe direction here.
const OUTBOUND_TABLE: &[(&str, &str)] = &[
    (r"\b(?:\d{1,3}\.){3}\d{1,3}\b", "[ADDR]"),
    (r"/(?:Users|home)/[A-Za-z0-9._-]+", "~"),
    (
        r"(?i)\b[a-z0-9-]+(?:\.[a-z0-9-]+)*\.(?:com|net|org|io|dev|ai|local|internal|corp|lan|cloud)\b",
        "[HOST]",
    ),
];

fn outbound_patterns() -> &'static Vec<(regex::Regex, &'static str)> {
    static PATTERNS: OnceLock<Vec<(regex::Regex, &'static str)>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        OUTBOUND_TABLE
            .iter()
            .map(|(pat, rep)| {
                (
                    regex::Regex::new(pat).expect("outbound pattern must compile"),
                    *rep,
                )
            })
            .collect()
    })
}

/// [`redact_secrets`] plus addresses, host names and home paths.
pub fn redact_outbound(input: &str) -> String {
    let mut out = redact_secrets(input);
    for (re, rep) in outbound_patterns() {
        out = re.replace_all(&out, *rep).into_owned();
    }
    out
}

/// [`redact_outbound`] over every string inside a JSON value, keys untouched.
pub fn redact_outbound_value(value: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::String(text) => Value::String(redact_outbound(text)),
        Value::Array(items) => Value::Array(items.iter().map(redact_outbound_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), redact_outbound_value(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
mod outbound_tests {
    use super::*;

    #[test]
    fn a_status_update_loses_secrets_hosts_addresses_and_home_paths() {
        let text = "disk full on build-7.corp.example.com (192.0.2.3) see /Users/jane/logs, \
                    token api_key=abcd1234efgh5678";
        let out = redact_outbound(text);
        for gone in ["example.com", "192.0.2.3", "jane", "abcd1234efgh5678"] {
            assert!(!out.contains(gone), "{gone} survived: {out}");
        }
        assert!(out.contains("disk full"), "{out}");
    }

    #[test]
    fn json_strings_are_cleaned_and_keys_kept() {
        let v = serde_json::json!({"text": "ping 192.0.2.9", "n": 3, "list": ["a.internal"]});
        let out = redact_outbound_value(&v);
        assert_eq!(out["text"], "ping [ADDR]");
        assert_eq!(out["n"], 3);
        assert_eq!(out["list"][0], "[HOST]");
    }
}
