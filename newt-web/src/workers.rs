//! Lookout reads a fresh snapshot on each GET. No command or approval
//! handle crosses into this view. Worker links leave it explicitly.
use crate::agents::{Registry, Snapshot};
use crate::shell::{self, escape};
use crate::{dock, store_paths};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use newt_core::worker_roster::{Activity, Attention, Source, Worker, WorkerRoster};
use newt_core::ConversationStore;
use std::sync::Arc;
use std::time::Duration;

mod acp;
mod evidence;

pub(crate) async fn index(State(reg): State<Arc<Registry>>, headers: HeaderMap) -> Response {
    let mut roster = WorkerRoster::default();
    let mut unknown = Vec::new();
    for worker in reg.scratch_workers() {
        roster.push(worker);
    }

    let (state, _) = store_paths();
    let local = tokio::task::spawn_blocking(move || ConversationStore::observe_workers(&state));
    let mut requests = tokio::task::JoinSet::new();
    for peer in dock::peers() {
        requests.spawn(async move {
            let (sessions, offers) =
                peer_snapshot(dock::peer_sessions(&peer), dock::peer_attention(&peer)).await;
            (peer, sessions, offers)
        });
    }
    if let Ok(Ok(workers)) = local.await {
        for worker in workers {
            roster.push(worker);
        }
    } else {
        unknown.push("Local conversations".to_string());
    }

    // Keep the configured order even if hosts reply in a different order.
    let mut responses = Vec::new();
    while let Some(response) = requests.join_next().await {
        match response {
            Ok(response) => responses.push(response),
            Err(_) => unknown.push("Dock".to_string()),
        }
    }
    responses.sort_by(|a, b| a.0.label.cmp(&b.0.label));
    for (peer, sessions, offers) in responses {
        add_peer(&mut roster, &mut unknown, &peer, sessions, offers);
    }
    unknown.sort();
    let mut body = roster_markup(roster, &unknown);
    if let Some(path) = acp::configured() {
        if let Ok(panel) = tokio::task::spawn_blocking(move || acp::panel(&path)).await {
            body.push_str(&panel);
        }
    }
    page(&headers, "Lookout", &body)
}

// Different peers run concurrently. On one route the attention request
// can overtake the list and the session link disappears. Read in order,
// using the same deadline and keeping whichever replies arrive.
async fn peer_snapshot<S, A, E, F>(
    sessions: impl std::future::Future<Output = Result<S, E>>,
    offers: impl std::future::Future<Output = Result<A, F>>,
) -> (Option<S>, Option<A>) {
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    let sessions = tokio::time::timeout_at(end, sessions).await;
    let offers = tokio::time::timeout_at(end, offers).await;
    (
        sessions.ok().and_then(Result::ok),
        offers.ok().and_then(Result::ok),
    )
}

fn take_offer(offers: &mut newt_mesh::DockAttention, session: &str) -> Attention {
    match offers.remove(session) {
        Some(Some(id)) => Attention::Open(id),
        Some(None) => Attention::Clear,
        None => Attention::Unknown,
    }
}

fn add_peer(
    roster: &mut WorkerRoster,
    unknown: &mut Vec<String>,
    peer: &dock::DockPeer,
    sessions: Option<Vec<dock::DockedSession>>,
    offers: Option<newt_mesh::DockAttention>,
) {
    // Each read can succeed without the other. An empty list has no row
    // on which to flag missing attention, so report it at the peer level.
    match &sessions {
        None => unknown.push(peer.label.clone()),
        Some(rows) if rows.is_empty() && offers.is_none() => {
            unknown.push(format!("{} attention", peer.label));
        }
        Some(_) => {}
    }
    let sessions = sessions.unwrap_or_default();
    let mut offers = offers.unwrap_or_default();
    for session in sessions {
        roster.push(Worker {
            attention: take_offer(&mut offers, &session.id),
            source: Source::Docked {
                route: peer.route(),
                id: session.id,
            },
            title: session.title,
            location: peer.label.clone(),
            activity: Activity::docked(session.live),
        });
    }
    // ListSessions is a bounded history. Link older decisions directly
    // to that peer's evidence without inferring a title or live owner.
    for (id, offer) in offers {
        let Some(offer) = offer else {
            continue;
        };
        roster.push(Worker {
            title: format!("Session {id}"),
            source: Source::Docked {
                route: peer.route(),
                id,
            },
            location: peer.label.clone(),
            activity: Activity::Unknown,
            attention: Attention::Open(offer),
        });
    }
}

fn roster_markup(roster: WorkerRoster, unknown: &[String]) -> String {
    let pending = roster.needing_attention();
    let rows = roster.into_rows();
    let incomplete =
        !unknown.is_empty() || rows.iter().any(|row| row.attention == Attention::Unknown);
    let decisions = match (incomplete, pending) {
        (true, 0) => "Decision count unknown".to_owned(),
        (true, _) => format!("At least {pending} awaiting a decision"),
        (false, _) => format!("{pending} awaiting a decision"),
    };
    let noun = if rows.len() == 1 { "worker" } else { "workers" };
    let mut html = format!(
        r#"<div class="intro"><div><h1>Lookout</h1>
        <p>Conversation roster · {} {noun} · {decisions}</p></div>
        <a href="/workers">Refresh</a></div>"#,
        rows.len()
    );
    for location in unknown {
        html.push_str(&format!(
            r#"<p class="unavailable">{} · status unknown</p>"#,
            escape(location)
        ));
    }
    if rows.is_empty() {
        html.push_str(r#"<p class="empty">No workers in the conversation roster. Open a conversation or start a scratch agent in newt-web.</p>"#);
    } else {
        html.push_str(r#"<ul class="workers" aria-label="Workers">"#);
        for row in rows {
            html.push_str(&row_markup(&row));
        }
        html.push_str("</ul>");
    }
    html
}

fn row_markup(row: &Worker) -> String {
    let (kind, link) = match &row.source {
        Source::Scratch(id) => ("Scratch", format!("/?tab={id}")),
        Source::Local(id) => ("Local", format!("/workers/local/{}", dock::pct(id))),
        Source::Docked { route, id } => (
            "Dock",
            format!(
                "/workers/dock?peer={}&amp;conv={}",
                dock::pct(route),
                dock::pct(id)
            ),
        ),
    };
    let label = if row.title.trim().is_empty() {
        "Untitled"
    } else {
        &row.title
    };
    let (class, activity) = match row.activity {
        Activity::Live => ("live", "Live"),
        Activity::Working => ("live", "Working"),
        Activity::Ready => ("live", "Ready"),
        Activity::Closed => ("quiet", "Closed"),
        Activity::NoOwner => ("quiet", "No owner"),
        Activity::Unknown => ("quiet", "Unknown"),
    };
    let attention = match &row.attention {
        Attention::Open(id) => format!(
            r#"<strong class="attention">Decision requested</strong><small class="offer">Offer {}</small>"#,
            escape(id)
        ),
        Attention::Unknown => "<small>Attention unknown</small>".to_owned(),
        Attention::Clear => String::new(),
    };
    format!(
        r#"<li><div><small>{kind} · {location}</small>
        <h2><a href="{link}">{title}</a></h2>{attention}</div>
        <span class="state {class}">{activity}</span></li>"#,
        location = escape(&row.location),
        title = escape(label)
    )
}

pub(crate) async fn local(Path(id): Path<String>, headers: HeaderMap) -> Response {
    let (state, _) = store_paths();
    let result =
        tokio::task::spawn_blocking(move || ConversationStore::observe_session(&state, &id)).await;
    let (record, turn_ids, offer) = match result {
        Ok(Ok(Some(row))) => row,
        Ok(Ok(None)) => return StatusCode::NOT_FOUND.into_response(),
        _ => return (StatusCode::SERVICE_UNAVAILABLE, "Session unavailable").into_response(),
    };
    let mut body = format!(
        r#"<a href="/workers">All workers</a><h1>{}</h1>"#,
        escape(&record.title)
    );
    body.push_str(&evidence::panel(
        &record.turns,
        &turn_ids,
        offer.as_ref().map(|o| o.instance_id.as_str()),
    ));
    body.push_str("<h2>Transcript</h2>");
    let snapshot = Snapshot {
        messages: record
            .turns
            .into_iter()
            .flat_map(|t| [("user".into(), t.user), ("assistant".into(), t.assistant)])
            .collect(),
        ..Snapshot::default()
    };
    body.push_str(&shell::transcript_fragment(&snapshot));
    page(&headers, &record.title, &body)
}

fn unavailable(error: &newt_mesh::DockError) -> &'static str {
    use newt_mesh::DockError;
    match error {
        DockError::Unreachable(_) | DockError::Timeout(_) => "Peer unavailable · status unknown",
        DockError::Refused(_) => "Read access refused",
        DockError::NotFound => "Session no longer found",
        DockError::Error(_) => "Evidence unavailable on this peer",
    }
}

pub(crate) async fn docked(Query(q): Query<crate::DockPanelQuery>, headers: HeaderMap) -> Response {
    let Some(peer) = dock::peer_by_route(&q.peer) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut body = format!(
        r#"<div class="intro"><a href="/workers">All workers</a>
        <a href="/dock/panel?peer={}&amp;conv={}">Open Dock panel</a></div>"#,
        dock::pct(&q.peer),
        dock::pct(&q.conv)
    );
    match dock::peer_evidence(&peer, &q.conv).await {
        Ok(record) => {
            body.push_str(&format!("<h1>{}</h1>", escape(&record.title)));
            body.push_str(&evidence::docked(&record));
        }
        Err(error) => {
            body.push_str(&format!(
                r#"<h1>{}</h1><p class="unavailable">{}</p>"#,
                escape(&peer.label),
                unavailable(&error)
            ));
        }
    }
    page(&headers, "Dock evidence", &body)
}

fn page(headers: &HeaderMap, title: &str, content: &str) -> Response {
    let nonce = newt_web::csp::Nonce::fresh();
    let body = format!(
        r#"<!doctype html><html lang="en"{theme}><head>
        <meta charset="utf-8">
        <meta name="viewport" content="width=device-width, initial-scale=1">
        <title>{title} · newt-web</title>
        <style nonce="{n}">{base}{css}</style>
        </head><body>
        <header><a href="/">newt-web</a><span>Read only</span></header>
        <main class="lookout">{content}</main></body></html>"#,
        theme = shell::theme_attr(headers),
        title = escape(title),
        n = nonce.as_str(),
        base = shell::STYLE,
        css = include_str!("../assets/workers.css")
    );
    shell::page_response(body, &nonce)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2611. Listing and reading attention concurrently on the same mesh
    /// route intermittently lost the session link in the real dock walkthrough.
    #[tokio::test]
    async fn one_peer_observes_only_one_roster_request_at_a_time() {
        let listed = std::cell::Cell::new(false);
        let (sessions, offers) = peer_snapshot(
            async {
                tokio::task::yield_now().await;
                listed.set(true);
                Ok::<_, ()>("session")
            },
            async {
                assert!(listed.get(), "attention raced the list request");
                Ok::<_, ()>("pending")
            },
        )
        .await;
        assert_eq!(sessions.unwrap(), "session");
        assert_eq!(offers.unwrap(), "pending");

        let partial = peer_snapshot(async { Err::<(), _>("missing") }, async {
            Ok::<_, ()>("offer")
        })
        .await;
        assert_eq!(partial, (None, Some("offer")));
    }

    fn peer_roster(
        sessions: Option<Vec<dock::DockedSession>>,
        offers: Option<newt_mesh::DockAttention>,
    ) -> String {
        let peer = dock::DockPeer {
            label: "Studio".into(),
            kind: dock::DockKind::Uplink { pubkey: [7; 32] },
        };
        let mut roster = WorkerRoster::default();
        let mut unknown = Vec::new();
        add_peer(&mut roster, &mut unknown, &peer, sessions, offers);
        roster_markup(roster, &unknown)
    }

    /// #2611. A pending ACP turn can be the only evidence on the page.
    /// An empty conversation roster says nothing about those workers.
    #[test]
    fn an_empty_conversation_roster_leaves_acp_activity_visible() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("events.jsonl");
        let session = newt_core::SessionId::new();
        newt_core::worker_roster::AcpTurn::CancelRequested
            .record(&path, session)
            .unwrap();
        let mut body = roster_markup(WorkerRoster::default(), &[]);
        body.push_str(&acp::panel(&path));
        assert!(body.contains("Cancel requested"));
        assert!(body.contains(&session.to_string()));
        assert!(body.contains("Conversation roster · 0 workers"));
        assert!(!body.contains("No workers to display"));
    }

    fn recent() -> dock::DockedSession {
        dock::DockedSession {
            id: "recent".into(),
            title: "Current work".into(),
            workspace: "project".into(),
            turns: 1,
            live: true,
        }
    }

    /// #2611 C4. An open offer outside ListSessions still names an exact
    /// session on its own peer. A listed session must only appear once.
    #[test]
    fn older_dock_offer_keeps_its_evidence_link() {
        let offers = newt_mesh::DockAttention::from([
            ("recent".into(), Some("current".into())),
            ("older/shared".into(), Some("waiting".into())),
            ("old-clear".into(), None),
        ]);
        let html = peer_roster(Some(vec![recent()]), Some(offers));
        assert!(html.contains("2 workers · 2 awaiting a decision"), "{html}");
        assert_eq!(html.matches("Offer current").count(), 1);
        assert_eq!(html.matches("Offer waiting").count(), 1);
        assert!(html.contains(&format!(
            "/workers/dock?peer=uplink%3A{}&amp;conv=older%2Fshared",
            "07".repeat(32)
        )));
        assert!(html.contains("Current work"));
        assert!(html.contains(">Live<"));
        assert!(html.contains(">Unknown<"));
        assert!(!html.contains("old-clear"));
        assert!(!html.contains("<form"));
    }

    /// #2611 I4. The list and attention reads can fail independently.
    /// Keep the evidence we received, without reporting a complete count.
    #[test]
    fn partial_dock_replies_keep_known_decisions_and_show_gaps() {
        let offers = newt_mesh::DockAttention::from([("older".into(), Some("waiting".into()))]);
        let html = peer_roster(None, Some(offers));
        assert!(html.contains("Studio · status unknown"));
        assert!(html.contains("Offer waiting"), "{html}");
        assert!(html.contains("At least 1 awaiting a decision"));
        assert!(html.contains(">Unknown<"));

        let html = peer_roster(Some(vec![recent()]), None);
        assert!(html.contains("Current work"));
        assert!(html.contains("Attention unknown"));
        assert!(!html.contains("0 awaiting a decision"));
        let html = peer_roster(Some(Vec::new()), None);
        assert!(html.contains("status unknown"));
        assert!(!html.contains("0 awaiting a decision"));

        let html = peer_roster(Some(Vec::new()), Some(newt_mesh::DockAttention::new()));
        assert!(html.contains("0 awaiting a decision"));
    }

    /// #2611 I1 and I4. A session title must never create a control.
    /// A lost dock or stale writer provides no failure verdict.
    #[test]
    fn unknown_status_and_text_cannot_create_actions() {
        let mut roster = WorkerRoster::default();
        roster.push(Worker {
            source: Source::Docked {
                route: "office & home".into(),
                id: "a/b".into(),
            },
            title: "<form>".into(),
            location: "<button>".into(),
            activity: Activity::Unknown,
            attention: Attention::Unknown,
        });
        let html = roster_markup(roster, &["<offline>".into()]);
        assert!(html.contains("office%20%26%20home&amp;conv=a%2Fb"));
        assert!(html.contains("&lt;form&gt;"));
        assert!(html.contains("&lt;offline&gt; · status unknown"));
        assert!(html.contains(">Unknown<"));
        for text in ["<form", "<button", "hx-post", "failed"] {
            assert!(!html.contains(text), "{html}");
        }
    }

    #[test]
    fn pending_offer_names_an_exact_local_session_and_instance() {
        let html = row_markup(&Worker {
            source: Source::Local("local-1".into()),
            title: "Sample".into(),
            location: "workspace".into(),
            activity: Activity::Live,
            attention: Attention::Open("offer-2".into()),
        });
        assert!(html.contains("/workers/local/local-1"));
        assert!(html.contains("Decision requested"));
        assert!(html.contains("Offer offer-2"));
    }

    /// #2611 I4. No reply and a reply reporting no decision are different.
    #[test]
    fn missing_offer_data_and_transport_loss_stay_unknown() {
        use newt_mesh::DockError;
        let mut offers = newt_mesh::DockAttention::from([
            ("one".into(), Some("offer-1".into())),
            ("two".into(), None),
        ]);
        assert_eq!(
            take_offer(&mut offers, "one"),
            Attention::Open("offer-1".into())
        );
        assert_eq!(take_offer(&mut offers, "two"), Attention::Clear);
        assert_eq!(take_offer(&mut offers, "three"), Attention::Unknown);
        for error in [
            DockError::Timeout("private".into()),
            DockError::unreachable("private"),
        ] {
            assert!(unavailable(&error).contains("status unknown"));
            assert!(!unavailable(&error).contains("private"));
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 13:37 EST | Date: 2026-12-27
