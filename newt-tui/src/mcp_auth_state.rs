use crate::mcp::{has_configured_authorization_header, has_credential_reference_header, McpStatus};
use crate::mcp_token::AuthState;
use newt_mcp_config::mcp::{McpServerEntry, McpTrust, TransportKind};

#[derive(Debug, PartialEq, Eq)]
enum Login {
    Needed,
    Optional,
    Unavailable,
}

#[derive(Debug)]
pub(crate) struct RowState {
    label: String,
    login: Login,
    disabled: bool,
}

impl RowState {
    pub(crate) fn pending(label: String) -> Self {
        Self {
            label,
            login: Login::Unavailable,
            disabled: false,
        }
    }

    pub(crate) fn label(&self) -> String {
        if self.disabled {
            format!("{} · disabled at startup", self.label)
        } else {
            self.label.clone()
        }
    }

    pub(crate) fn can_login(&self) -> bool {
        self.login != Login::Unavailable
    }

    pub(crate) fn needs_login(&self) -> bool {
        self.login == Login::Needed
    }
}

pub(crate) fn classify(
    entry: &McpServerEntry,
    saved: Option<&AuthState>,
    live: Option<&McpStatus>,
) -> RowState {
    use Login::{Needed, Optional, Unavailable};
    let (label, login) = match (entry.transport, live, saved) {
        _ if entry.suppress_import => ("suppressed import".into(), Unavailable),
        _ if entry.trust != McpTrust::Trusted => {
            ("untrusted · import required".into(), Unavailable)
        }
        (
            TransportKind::Stdio,
            Some(McpStatus::Skipped {
                operator_stdio_detail: Some(detail),
                ..
            }),
            _,
        ) => (detail.clone(), Unavailable),
        (TransportKind::Stdio, Some(McpStatus::Skipped { reason, .. }), _)
            if crate::mcp::closed_during_initialize(reason) =>
        {
            (
                "stdio closed during initialize · check the server runtime".into(),
                Unavailable,
            )
        }
        (TransportKind::Stdio, _, _) => {
            ("stdio · server manages authentication".into(), Unavailable)
        }
        (TransportKind::Sse, _, _) => {
            ("legacy SSE · browser login unavailable".into(), Unavailable)
        }
        _ if entry.url.is_none() => ("missing HTTP endpoint".into(), Unavailable),
        _ if has_configured_authorization_header(entry)
            || has_credential_reference_header(entry) =>
        {
            (
                "configured header · browser login unavailable".into(),
                Unavailable,
            )
        }
        (
            _,
            Some(McpStatus::Rejected {
                invalid_grant: true,
                ..
            }),
            _,
        ) => (
            "saved login rejected (invalid_grant) · needs sign-in".into(),
            Needed,
        ),
        (_, Some(McpStatus::Rejected { .. }), _) => ("HTTP 401 · needs sign-in".into(), Needed),
        (
            _,
            Some(McpStatus::Skipped {
                http_status: Some(code @ 500..=599),
                ..
            }),
            _,
        ) => (format!("unreachable (HTTP {code})"), Unavailable),
        (_, Some(McpStatus::Skipped { .. }), _) => {
            ("connection failed · reconnect to diagnose".into(), Optional)
        }
        (_, _, Some(AuthState::Valid)) => ("signed in (saved login)".into(), Optional),
        (_, _, Some(AuthState::Expired)) => {
            ("saved login expired · refresh available".into(), Optional)
        }
        (_, _, Some(AuthState::NeedsFlow | AuthState::NeedsMigration)) => {
            ("needs sign-in".into(), Needed)
        }
        (_, Some(McpStatus::Connected { .. }), _) => {
            ("connected · no auth configured".into(), Optional)
        }
        _ if entry.oauth_client_id.is_some() => ("needs sign-in".into(), Needed),
        _ => ("no auth configured · sign in via discovery".into(), Needed),
    };
    RowState {
        label,
        login,
        // A suppression marker is disabled by construction; its label says so.
        disabled: !entry.enabled && !entry.suppress_import,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth_command::test_http_entry;
    use crate::mcp_token::OAuthGrantRejected;
    use newt_mcp_client::HttpStatusError;

    #[test]
    fn classifies_saved_and_live_evidence_without_displaying_error_text() {
        let http = test_http_entry("one");
        let mut stdio = http.clone();
        stdio.transport = TransportKind::Stdio;
        let failure = |code| {
            McpStatus::from_error(&anyhow::Error::new(HttpStatusError::new(
                code,
                "sensitive detail",
                "sensitive body",
            )))
        };
        let cases = [
            (
                &http,
                Some(AuthState::Unregistered),
                None,
                "no auth configured",
                true,
                true,
            ),
            (
                &http,
                Some(AuthState::Valid),
                None,
                "signed in",
                true,
                false,
            ),
            (
                &http,
                Some(AuthState::Expired),
                None,
                "refresh available",
                true,
                false,
            ),
            (
                &http,
                Some(AuthState::Valid),
                Some(McpStatus::from_error(&anyhow::Error::new(
                    OAuthGrantRejected,
                ))),
                "invalid_grant",
                true,
                true,
            ),
            (
                &http,
                Some(AuthState::Valid),
                Some(failure(401)),
                "HTTP 401",
                true,
                true,
            ),
            (
                &http,
                Some(AuthState::NeedsFlow),
                Some(failure(502)),
                "unreachable (HTTP 502)",
                false,
                false,
            ),
            (
                &http,
                None,
                Some(McpStatus::skipped("sensitive: HTTP 401".into())),
                "connection failed",
                true,
                false,
            ),
            (
                &stdio,
                None,
                Some(McpStatus::Skipped {
                    cause: crate::mcp::StartupCause::Connection,
                    reason: "generic connection failure".into(),
                    operator_stdio_detail: Some(
                        "exit status 2 · stderr: configuration missing".into(),
                    ),
                    http_status: None,
                }),
                "exit status 2 · stderr: configuration missing",
                false,
                false,
            ),
            (
                &stdio,
                None,
                Some(McpStatus::skipped(
                    "sensitive: server closed the connection during `initialize`".into(),
                )),
                "stdio closed during initialize",
                false,
                false,
            ),
        ];
        for (entry, saved, status, expected, manual, batch) in cases {
            let row = classify(entry, saved.as_ref(), status.as_ref());
            assert!(row.label().contains(expected), "{row:?}");
            assert!(!row.label().contains("sensitive"), "{row:?}");
            assert_eq!((row.can_login(), row.needs_login()), (manual, batch));
        }
    }

    /// The marker used to show only on rows that can sign in, so a disabled
    /// stdio row looked enabled in the picker. A suppression marker is disabled
    /// by construction and keeps its own label.
    #[test]
    fn every_disabled_row_says_so_but_a_suppression_marker_keeps_its_own_label() {
        let mut entry = test_http_entry("local");
        entry.transport = TransportKind::Stdio;
        entry.enabled = false;
        let row = classify(&entry, None, None);
        assert!(!row.can_login(), "{row:?}");
        assert!(row.label().ends_with("· disabled at startup"), "{row:?}");
        entry.suppress_import = true;
        assert_eq!(classify(&entry, None, None).label(), "suppressed import");
    }

    #[test]
    fn batch_includes_disabled_servers_needing_login_and_excludes_ineligible_rows() {
        let mut entry = test_http_entry("one");
        entry.enabled = false;
        let row = classify(&entry, None, None);
        assert!(
            row.can_login() && row.needs_login() && row.label().contains("disabled at startup")
        );
        entry.trust = McpTrust::Untrusted;
        let row = classify(&entry, Some(&AuthState::NeedsFlow), None);
        assert!(!row.can_login() && !row.needs_login() && row.label().contains("untrusted"));
        entry.trust = McpTrust::Trusted;
        entry.enabled = true;
        entry.headers.insert(
            "X-API-Key".into(),
            newt_mcp_config::mcp::SecretValue::Literal("${MCP_KEY}".into()),
        );
        let row = classify(&entry, None, None);
        assert!(!row.can_login() && !row.needs_login());
    }
}

// Model: gpt-6.2-astra | Harness: Codex | Operator: S Hartsock | Time: 20:10 EST | Date: 2026-12-09
