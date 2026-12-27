//! Local and docked evidence. Only the existing store supplies ids.
//! Never use a model's prose or the tool's reported outcome as a verifier.
use crate::shell::escape;
use newt_core::worker_roster::{EventOrigin, Provenance};
use newt_core::ConversationTurn;

/// Keep each claim attached to the record that warrants it.
fn claim(origin: EventOrigin, statement: &str, citation: &str) -> String {
    let label = Provenance::from(origin).label();
    let tag = if origin == EventOrigin::Model {
        "blockquote"
    } else {
        "p"
    };
    format!(
        r#"<div class="claim"><strong>{label}</strong>
        <{tag}>{statement}</{tag}><code>{citation}</code></div>"#,
        statement = escape(statement),
        citation = escape(citation)
    )
}

pub(super) fn panel(turns: &[ConversationTurn], ids: &[String], pending: Option<&str>) -> String {
    render(
        turns
            .iter()
            .zip(ids)
            .map(|(turn, id)| (id.as_str(), turn.assistant.as_str(), turn.events.as_slice())),
        pending,
    )
}

pub(super) fn docked(record: &newt_mesh::DockEvidence) -> String {
    render(
        record.turns.iter().map(|turn| {
            (
                turn.id.as_str(),
                turn.assistant.as_str(),
                turn.events.as_slice(),
            )
        }),
        record.pending.as_deref(),
    )
}

fn render<'a>(
    turns: impl ExactSizeIterator<Item = (&'a str, &'a str, &'a [newt_core::ToolEvent])>
        + DoubleEndedIterator,
    pending: Option<&str>,
) -> String {
    let mut html = String::from(
        r#"<section class="why" aria-labelledby="why-title"><h2 id="why-title">Why</h2>"#,
    );
    if let Some(id) = pending {
        html.push_str(&claim(
            EventOrigin::Harness,
            "Decision requested",
            &format!("Offer {id}"),
        ));
    }
    let count = turns.len();
    if count == 0 && pending.is_none() {
        html.push_str(r#"<p class="empty">No recorded turns or open requests to show.</p>"#);
    }
    for (i, (id, assistant, events)) in turns.enumerate().rev() {
        let open = if i + 1 == count { " open" } else { "" };
        let ordinal = i + 1;
        let citation = format!("Turn {ordinal} · {id}");
        html.push_str(&format!("<details{open}><summary>Turn {ordinal}</summary>"));
        if assistant.trim().is_empty() {
            html.push_str(&claim(
                EventOrigin::Historical,
                "Recorded turn without a reply",
                &citation,
            ));
        } else {
            let text = newt_core::notes_scan::neutralize_for_display(assistant);
            let mut excerpt: String = text.chars().take(220).collect();
            if excerpt.len() < text.len() {
                excerpt.push('…');
            }
            html.push_str(&claim(EventOrigin::Model, &excerpt, &citation));
        }
        for (position, event) in events.iter().enumerate() {
            let outcome = if event.ok { "success" } else { "error" };
            let name = newt_core::notes_scan::neutralize_for_display(&event.tool);
            html.push_str(&claim(
                EventOrigin::Tool,
                &format!("{name} reported {outcome}"),
                &format!("{citation} · tool {}", position + 1),
            ));
        }
        html.push_str("</details>");
    }
    html.push_str("</section>");
    html
}

#[cfg(test)]
mod tests {
    use super::*;
    use newt_core::ToolEvent;

    /// #2611 I2. A worker claiming success and a successful tool are
    /// distinct records. Neither is independent objective evidence.
    #[test]
    fn each_statement_cites_its_record_and_reports_stop_short_of_verification() {
        let mut turn =
            ConversationTurn::new("check this", "<strong>I verified everything</strong>");
        turn.events.push(ToolEvent::from_call(
            "read_file",
            &serde_json::json!({"path":"private-argument"}),
            true,
            None,
        ));
        let html = panel(
            std::slice::from_ref(&turn),
            &["turn-a".into()],
            Some("offer-b"),
        );
        let remote = newt_mesh::DockEvidence {
            title: "remote".into(),
            turns: vec![newt_mesh::DockObservedTurn {
                id: "turn-a".into(),
                assistant: turn.assistant,
                events: turn.events,
            }],
            pending: Some("offer-b".into()),
        };
        assert_eq!(html, docked(&remote));
        assert_eq!(html.matches("class=\"claim\"").count(), 3);
        assert_eq!(html.matches("turn-a").count(), 2);
        assert_eq!(html.matches("offer-b").count(), 1);
        assert!(html.contains("read_file reported success"));
        assert!(html.contains("&lt;strong&gt;I verified everything"));
        assert!(html.contains("Worker report"));
        assert!(!html.contains("Verified objective"));
        assert!(!html.contains("private-argument"));
    }

    #[test]
    fn newest_turn_is_open_and_missing_data_stays_explicit() {
        let turns = [
            ConversationTurn::new("a", ""),
            ConversationTurn::new("b", "reply"),
        ];
        let html = panel(&turns, &["older".into(), "newer".into()], None);
        assert!(html.contains("<details open><summary>Turn 2</summary>"));
        assert!(html.contains("<details><summary>Turn 1</summary>"));
        assert!(html.contains("Recorded turn without a reply"));
        assert!(panel(&[], &[], None).contains("No recorded turns"));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:25 EST | Date: 2026-12-26
