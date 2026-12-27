//! Project the configured event journal only. A custom web state root
//! must explicitly name its matching journal or skip ACP observations.
use super::escape;
use newt_core::event_journal::{journal_path, JOURNAL_PATH_ENV};
use newt_core::worker_roster::AcpTurn;
use std::path::PathBuf;

fn selected(custom_state: bool, explicit: bool) -> bool {
    !custom_state || explicit
}

pub(super) fn configured() -> Option<PathBuf> {
    let custom_state = std::env::var_os("NEWT_WEB_STATE_DIR").is_some();
    let explicit = std::env::var_os(JOURNAL_PATH_ENV).is_some();
    if selected(custom_state, explicit) {
        journal_path()
    } else {
        None
    }
}

fn awaiting_cancel(state: AcpTurn) -> bool {
    matches!(state, AcpTurn::CancelRequested | AcpTurn::StillRunning)
}

pub(super) fn panel(path: &std::path::Path) -> String {
    const LIMIT: usize = 30;
    // Resolve the latest observation per session before limiting the panel.
    // Only a later observation of that same session can supersede a request.
    let Ok(mut rows) = AcpTurn::latest(path, usize::MAX) else {
        return r#"<p class="unavailable">ACP activity unknown · journal unavailable</p>"#.into();
    };
    if rows.is_empty() {
        return String::new();
    }
    let mut html = String::from(r#"<section class="why"><h2>Recent ACP activity</h2>"#);
    if rows.len() > LIMIT {
        // Stable priority preserves journal order within each group.
        rows.sort_by_key(|(_, state, _)| !awaiting_cancel(*state));
        let hidden = rows[LIMIT..]
            .iter()
            .filter(|(_, state, _)| awaiting_cancel(*state))
            .count();
        html.push_str(&format!("<p>Showing {LIMIT} of {} sessions.", rows.len()));
        if hidden > 0 {
            let noun = if hidden == 1 { "session" } else { "sessions" };
            html.push_str(&format!(" Cancel requested in {hidden} additional {noun}."));
        }
        html.push_str("</p>");
        rows.truncate(LIMIT);
    }
    for (session, state, reference) in rows {
        let text = match state {
            AcpTurn::Started => "Turn started",
            AcpTurn::CancelRequested => "Cancel requested",
            AcpTurn::StillRunning => "Cancel requested · still running at last check",
            AcpTurn::Terminated => "Turn terminated",
            AcpTurn::Completed => "Turn completed",
            AcpTurn::Unknown => "Turn status unknown",
        };
        html.push_str(&format!(
            r#"<div class="claim"><strong>{text}</strong><p>Session {session}</p>
            <code>Journal {}</code></div>"#,
            escape(&reference),
        ));
    }
    html.push_str("</section>");
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_isolated_dashboard_does_not_inherit_another_sessions_journal() {
        assert!(!selected(true, false));
        assert!(selected(true, true));
        assert!(selected(false, false));
    }

    /// #2611 I3. Later traffic from other sessions cannot settle an
    /// outstanding cancellation. Keep each latest observation and its citation.
    #[test]
    fn pending_cancellations_outlive_the_recent_activity_window() {
        use newt_core::{event_journal::read_head, SessionId};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("events.jsonl");
        let waiting = SessionId::new();
        let running = SessionId::new();
        AcpTurn::CancelRequested.record(&path, waiting).unwrap();
        let waiting_ref = read_head(&path).unwrap();
        AcpTurn::CancelRequested.record(&path, running).unwrap();
        AcpTurn::StillRunning.record(&path, running).unwrap();
        let running_ref = read_head(&path).unwrap();
        for _ in 0..30 {
            AcpTurn::Completed.record(&path, SessionId::new()).unwrap();
        }

        // The journal API retains its caller's strict recency limit.
        let recent = AcpTurn::latest(&path, 30).unwrap();
        assert_eq!(recent.len(), 30);
        assert!(recent
            .iter()
            .all(|(_, state, _)| *state == AcpTurn::Completed));

        let page = panel(&path);
        assert!(page.contains(&waiting_ref));
        assert!(page.contains(&running_ref));
        assert_eq!(page.matches("Cancel requested").count(), 2);
        assert!(page.contains("still running at last check"));
        assert!(page.contains("Showing 30 of 32 sessions"));
        assert_eq!(page.matches("Journal ").count(), 30);

        AcpTurn::Terminated.record(&path, running).unwrap();
        let page = panel(&path);
        assert!(page.contains(&waiting_ref));
        assert!(!page.contains(&running_ref));
        assert_eq!(page.matches("Cancel requested").count(), 1);
        assert!(page.contains("Turn terminated"));
    }

    /// #2611 I3. If even the cancellations exceed the panel, state how
    /// many are out of view and keep the most recent citations visible.
    #[test]
    fn pending_cancellation_overflow_is_explicit_and_bounded() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("events.jsonl");
        let oldest = newt_core::SessionId::new();
        AcpTurn::CancelRequested.record(&path, oldest).unwrap();
        for _ in 0..31 {
            AcpTurn::CancelRequested
                .record(&path, newt_core::SessionId::new())
                .unwrap();
        }
        let page = panel(&path);
        assert!(page.contains("Cancel requested in 2 additional sessions"));
        assert!(page.contains(&newt_core::event_journal::read_head(&path).unwrap()));
        assert!(!page.contains(&oldest.to_string()));
        assert_eq!(page.matches("Journal ").count(), 30);
    }

    /// #2611 I3. A request, and even prolonged waiting, cannot render
    /// confirmed termination. A broken chain supplies no such evidence either.
    #[test]
    fn only_an_observed_driver_exit_displays_termination() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("events.jsonl");
        let session = newt_core::SessionId::new();
        assert!(panel(&path).is_empty());
        for state in [AcpTurn::CancelRequested, AcpTurn::StillRunning] {
            state.record(&path, session).unwrap();
            let page = panel(&path);
            assert!(page.contains("Cancel requested"));
            assert!(!page.contains("terminated"));
            assert!(page.contains(&session.to_string()));
            assert!(page.contains(&newt_core::event_journal::read_head(&path).unwrap()));
        }
        AcpTurn::Terminated.record(&path, session).unwrap();
        assert!(panel(&path).contains("Turn terminated"));
        std::fs::write(&path, "damaged").unwrap();
        assert!(panel(&path).contains("ACP activity unknown"));
        assert!(!panel(&path).contains("terminated"));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:18 EST | Date: 2026-12-26
