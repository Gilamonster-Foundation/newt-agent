//! #3781: the ephemeral row while an accepted turn has no output of its own.

use std::time::Instant;

use super::{Row, CLOCK_TICK};

/// A newline can leave a color reset alone at the start of the next
/// row. Those bytes must stay in the stream for the next text fragment
/// but have no visible content to displace the activity row.
pub(super) fn has_output(partial: &[u8]) -> bool {
    !partial.is_empty() && super::visible_width(partial) > 0
}

/// A fallback for silent periods. Real output owns the same row as soon as
/// it arrives. Keep the acceptance clock running underneath it.
pub(super) fn row(
    working: Option<Instant>,
    closing: Option<Instant>,
    now: Instant,
    presses: u32,
) -> Row {
    let (since, label) = if let Some(since) = closing {
        (since, "shutting down…".into())
    } else if let Some(since) = working {
        (
            since,
            newt_core::tty::spinner::effective_label("working…", presses),
        )
    } else {
        return Vec::new();
    };
    let spent = now.saturating_duration_since(since);
    newt_core::tty::format_spinner(
        (spent.as_millis() / CLOCK_TICK.as_millis()) as usize,
        spent.as_secs_f32(),
        &label,
        0,
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #3781: the status stays alive during a long first-token wait. An
    /// interrupt or shutdown replaces the label, and idle clears the row.
    #[test]
    fn a_silent_turn_has_a_live_status_until_it_ends() {
        let mut stream = super::super::TranscriptStream::new();
        stream.feed(b"warning\r\n\x1b[0m");
        assert!(!has_output(stream.partial()));
        stream.feed(b"first token");
        assert!(has_output(stream.partial()));
        stream.feed(b"\r\n");
        assert!(!has_output(stream.partial()));
        let start = Instant::now();
        let next = start + CLOCK_TICK;
        let later = start + std::time::Duration::from_secs(40);
        let status = |now, presses, closing| {
            String::from_utf8(row(Some(start), closing, now, presses)).unwrap()
        };
        let first = status(start, 0, None);
        assert!(first.contains("working… 0.0s"));
        assert_ne!(first.chars().next(), status(next, 0, None).chars().next());
        assert!(status(later, 0, None).contains("working… 40.0s"));
        assert!(status(later, 2, None).contains("interrupting… (×2"));
        assert!(status(later, 2, Some(later)).contains("shutting down… 0.0s"));
        assert!(row(None, None, later, 0).is_empty());
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:11 EST | Date: 2026-12-25
