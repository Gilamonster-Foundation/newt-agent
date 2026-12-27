//! Select the chat presentation before taking the terminal. A pane is
//! another terminal. Its name does not predict its geometry or protocol.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Presentation {
    Stream(&'static str),
    Docked,
    Framed,
}

impl Presentation {
    fn parse(value: Option<&str>) -> Option<Self> {
        match value {
            Some("stream") => Some(Self::Stream("requested by the operator")),
            Some("docked") => Some(Self::Docked),
            Some("framed") => Some(Self::Framed),
            _ => None,
        }
    }

    pub(crate) fn requested() -> Option<Self> {
        Self::parse(std::env::var("NEWT_TUI_PRESENTATION").ok().as_deref())
    }
}

#[cfg(feature = "rich-tui")]
impl Presentation {
    // A compact prompt still needs an editable row, feedback, status and
    // some transcript. A one-row pinned header needs a larger body.
    pub(crate) fn at_size(cols: u16, rows: u16, pin: bool) -> Self {
        if cols < 12 || rows < 5 {
            Self::Stream("terminal smaller than 12 columns by 5 rows")
        } else if pin && cols >= 20 && rows >= 8 {
            Self::Framed
        } else {
            Self::Docked
        }
    }

    fn select(
        enabled: bool,
        term: Option<&str>,
        size: Option<(u16, u16)>,
        requested: Option<Self>,
    ) -> Self {
        if let Some(stream @ Self::Stream(_)) = requested {
            stream
        } else if !enabled {
            Self::Stream("plain mode or redirected input or output")
        } else if term.is_some_and(|t| t.eq_ignore_ascii_case("dumb")) {
            Self::Stream("terminal disclaims cursor control")
        } else if let Some((cols, rows)) = size {
            // A saved header choice or explicit layout is applied when
            // the session binds its sources. Neither can add capabilities.
            Self::at_size(cols, rows, requested == Some(Self::Framed))
        } else {
            Self::Stream("terminal size unavailable")
        }
    }
}

#[cfg(feature = "rich-tui")]
impl std::fmt::Display for Presentation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stream(reason) => write!(f, "Stream ({reason})"),
            Self::Docked => f.write_str("Docked"),
            Self::Framed => f.write_str("Framed (experimental)"),
        }
    }
}

/// Whether a launcher can request a fullscreen splash. A plain prompt
/// does not prevent an explicit splash on a capable terminal.
#[cfg(feature = "rich-tui")]
pub fn splash_supported() -> bool {
    can_draw(newt_core::FooterMode::Auto)
}

/// Share the decision between the inline banner and the input surface.
/// Pipes never need a terminal probe, even with a forced footer.
#[cfg(feature = "rich-tui")]
pub(crate) fn can_draw(mode: newt_core::FooterMode) -> bool {
    use std::io::{self, IsTerminal};
    let stdin = io::stdin().is_terminal();
    let stdout = io::stdout().is_terminal();
    let requested = Presentation::requested();
    let enabled = crate::prompt::rich_surface_selected(mode, stdin, stdout);
    let size = (enabled && !matches!(requested, Some(Presentation::Stream(_))))
        .then(crossterm::terminal::size)
        .and_then(Result::ok);
    let term = std::env::var("TERM").ok();
    let selected = Presentation::select(enabled, term.as_deref(), size, requested);
    if stdin && stdout {
        tracing::debug!(%selected, ?size, "Terminal selection before applying layout preferences");
    }
    !matches!(selected, Presentation::Stream(_))
}

#[cfg(all(test, feature = "rich-tui"))]
mod tests {
    use super::Presentation::{self, Docked, Framed, Stream};

    /// #3805. A forced footer cannot supply missing capabilities, and
    /// a large terminal alone never opts the user into a pinned header.
    #[test]
    fn only_capable_interactive_terminals_mount_a_footer() {
        for (enabled, term, size) in [
            (false, Some("xterm"), Some((80, 24))),
            (true, Some("dumb"), Some((80, 24))),
            (true, Some("DUMB"), Some((80, 24))),
            (true, None, None),
            (true, None, Some((11, 32))),
            (true, Some("xterm"), Some((120, 4))),
        ] {
            for requested in [None, Some(Docked), Some(Framed)] {
                assert!(
                    matches!(Presentation::select(enabled, term, size, requested), Stream(reason) if !reason.is_empty())
                );
            }
        }
        for term in [Some("xterm-256color"), Some("screen"), None] {
            for size in [(12, 5), (120, 50)] {
                assert_eq!(Presentation::select(true, term, Some(size), None), Docked);
            }
        }
        assert_eq!(Presentation::at_size(19, 8, true), Docked);
        assert_eq!(Presentation::at_size(20, 7, true), Docked);
        assert_eq!(Presentation::at_size(20, 8, true), Framed);
        assert_eq!(Presentation::at_size(80, 24, false), Docked);
    }

    /// #3805. One override vocabulary covers all three launch choices.
    #[test]
    fn an_explicit_mode_respects_the_terminal_and_explains_its_choice() {
        let select = |value, size| {
            Presentation::select(true, Some("xterm"), Some(size), Presentation::parse(value))
        };
        for value in [None, Some(""), Some("invalid"), Some("docked")] {
            assert_eq!(select(value, (120, 50)), Docked);
        }
        assert_eq!(select(Some("framed"), (19, 8)), Docked);
        assert_eq!(
            select(Some("framed"), (20, 8)).to_string(),
            "Framed (experimental)"
        );
        assert_eq!(
            select(Some("stream"), (120, 50)).to_string(),
            "Stream (requested by the operator)"
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:13 EST | Date: 2026-12-26
