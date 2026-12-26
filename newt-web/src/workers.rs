//! Lookout reads a fresh snapshot on each GET. No command or approval
//! handle crosses into this view. Worker links leave it explicitly.
use crate::agents::{Registry, Snapshot};
use crate::shell::{self, escape};
use crate::{dock, store_paths};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use newt_core::worker_roster::{Activity, Attention, Source, Worker, WorkerRoster};
use newt_core::ConversationStore;
use std::sync::Arc;
use std::time::Duration;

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
            let result =
                tokio::time::timeout(Duration::from_secs(5), dock::peer_sessions(&peer)).await;
            (peer, result)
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
            Ok((peer, Ok(Ok(sessions)))) => responses.push((peer, sessions)),
            Ok((peer, _)) => unknown.push(peer.label),
            Err(_) => unknown.push("Dock".to_string()),
        }
    }
    responses.sort_by(|a, b| a.0.label.cmp(&b.0.label));
    for (peer, sessions) in responses {
        for session in sessions {
            roster.push(Worker {
                source: Source::Docked {
                    route: peer.route(),
                    id: session.id,
                },
                title: session.title,
                location: peer.label.clone(),
                activity: Activity::docked(session.live),
                attention: Attention::Unknown,
            });
        }
    }
    unknown.sort();
    page(&headers, "Lookout", &roster_markup(roster, &unknown))
}

fn roster_markup(roster: WorkerRoster, unknown: &[String]) -> String {
    let pending = roster.needing_attention();
    let rows = roster.into_rows();
    let noun = if rows.len() == 1 { "worker" } else { "workers" };
    let mut html = format!(
        r#"<div class="intro"><div><h1>Lookout</h1>
        <p>{} {noun} · {pending} awaiting a decision</p></div>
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
        html.push_str(r#"<p class="empty">No workers to display. Open a conversation or start a scratch agent in newt-web.</p>"#);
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
                "/dock/panel?peer={}&amp;conv={}",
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
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 21:50 EST | Date: 2026-12-25
