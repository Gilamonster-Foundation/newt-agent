//! A local, display-only view of the last saved exchange. It is constructed
//! from the same validated record as the restore and shown only after the
//! session holds the conversation. Never replay commands or tool events.
use newt_core::{tty, ConversationTurn};

#[derive(Debug, PartialEq)]
pub(crate) struct Notice {
    pub(crate) banner: String,
    last: Option<(String, String)>,
}

fn literal(text: &str) -> String {
    let clean = tty::width::strip_ansi(text);
    let clean: String = clean
        .chars()
        .filter(|c| !matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    // Redact before clipping, even when a credential crosses the cutoff.
    // Avoid measuring or storing an entire long response in the presenter.
    let safe = newt_core::redact_secrets(&clean);
    let mut chars = safe.chars();
    let mut excerpt: String = chars.by_ref().take(4096).collect();
    if chars.next().is_some() {
        excerpt.push('…');
    }
    excerpt.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Notice {
    pub(crate) fn new(banner: String, turns: &[ConversationTurn]) -> Self {
        let last = turns.iter().rev().find(|turn| {
            !turn.user.trim().is_empty()
                && !(turn.assistant.is_empty()
                    && turn.user.starts_with(newt_core::agentic::SUMMARY_PREFIX))
        });
        Self {
            banner: match banner.rsplit_once("\nwarning: ") {
                Some((title, warning)) => {
                    format!("{}\nwarning: {}", literal(title), literal(warning))
                }
                None => literal(&banner),
            },
            last: last.map(|turn| (literal(&turn.user), literal(&turn.assistant))),
        }
    }

    /// Keep both speakers in view even on a short terminal. Clip by display
    /// cells, after redaction. The full exchange remains in the transcript.
    pub(crate) fn lines(&self, cols: usize, height: usize, key: Option<&str>) -> Vec<String> {
        let width = cols.saturating_sub(1).max(1);
        let mut lines = tty::wrap_line(&self.banner, width);
        let Some((user, assistant)) = &self.last else {
            return lines;
        };
        let budget = height.saturating_sub(6 + lines.len()).clamp(2, 12);
        let mut preview = |speaker: &str, text: &str, limit: usize| {
            let prefix = format!("{speaker:<5} ");
            let available = width.saturating_sub(prefix.len()).max(2);
            let mut rows = tty::wrap_line(text, available);
            if rows.len() > limit {
                rows.truncate(limit);
                if let Some(last) = rows.last_mut() {
                    while tty::str_width(last) >= available {
                        last.pop();
                    }
                    last.push('…');
                }
            }
            for (i, row) in rows.into_iter().enumerate() {
                let label = if i == 0 { &prefix } else { "      " };
                lines.push(format!("{label}{row}"));
            }
        };
        preview("You", user, (budget / 3).max(1));
        let reply = if assistant.is_empty() {
            "(no reply saved)"
        } else {
            assistant
        };
        preview(
            &newt_core::build_info::agent_title(),
            reply,
            budget - (budget / 3).max(1),
        );
        let hint = match key {
            Some(key) if width < 37 => format!("{key} · /transcript"),
            Some(key) => format!("{key} full transcript  ·  /transcript"),
            None => "/transcript opens the full conversation".to_owned(),
        };
        lines.extend(tty::wrap_line(&hint, width));
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_preview_uses_the_last_exchange_and_skips_persisted_compaction() {
        let turns = [
            ConversationTurn::new("Earlier", "Old reply"),
            ConversationTurn::new("Show me the patch", "No changes yet"),
            ConversationTurn::new(format!("{}summary", newt_core::agentic::SUMMARY_PREFIX), ""),
        ];
        let notice = Notice::new("Resumed example".into(), &turns);
        let text = notice.lines(80, 24, Some("F8")).join("\n");
        for wanted in [
            "Resumed example",
            "Show me the patch",
            "No changes yet",
            "F8",
            "/transcript",
        ] {
            assert!(text.contains(wanted), "{text}");
        }
        for hidden in ["Earlier", "Old reply", "summary"] {
            assert!(!text.contains(hidden), "{text}");
        }
        assert_eq!(
            Notice::new("No turns".into(), &[]).lines(80, 24, None),
            ["No turns"]
        );
    }

    #[test]
    fn resume_preview_redacts_before_clipping_and_preserves_restore_warnings() {
        let turn = ConversationTurn::new("password=fixture-only", "");
        let notice = Notice::new("Resumed\nwarning: unavailable persona".into(), &[turn]);
        let lines = notice.lines(80, 24, Some("F8")).join("\n");
        assert!(lines.contains("[REDACTED]") && !lines.contains("fixture-only"));
        assert!(lines.contains("\nwarning: unavailable persona"));
        assert!(lines.contains("(no reply saved)"));
    }

    #[test]
    fn resume_preview_is_terminal_safe_bounded_and_plain_uses_the_same_shortcut() {
        let turns = [ConversationTurn::new(
            format!("\x1b]0;bad title\x07\u{202e}ask\r\n{}", "界".repeat(120)),
            format!("\x1b[2Jreply {}", "tail ".repeat(100)),
        )];
        let notice = Notice::new("Example".into(), &turns);
        let rows = notice.lines(40, 14, None);
        assert!(rows.iter().all(|row| tty::str_width(row) < 40), "{rows:?}");
        let text = rows.join(" ");
        for wanted in ["ask", "reply", "…", "/transcript"] {
            assert!(text.contains(wanted), "{text}");
        }
        assert!(!text.contains("F8") && !text.contains("bad title"));
        assert!(!text.contains(['\x1b', '\u{202e}', '\r']));
    }
}
