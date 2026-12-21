//! Select the chat presentation before taking the terminal. A pane is
//! another terminal. Its name does not predict its geometry or protocol.
use crate::prompt::rich_surface_selected;
use std::io::{self, IsTerminal};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Presentation {
    Stream(&'static str),
    Docked,
    Framed,
}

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

    fn select(enabled: bool, term: Option<&str>, size: Option<(u16, u16)>) -> Self {
        if !enabled {
            Self::Stream("plain mode or redirected input or output")
        } else if term.is_some_and(|t| t.eq_ignore_ascii_case("dumb")) {
            Self::Stream("terminal disclaims cursor control")
        } else if let Some((cols, rows)) = size {
            // The session applies the requested header after binding the
            // operator's layout. Both Rich modes use one input owner.
            Self::at_size(cols, rows, false)
        } else {
            Self::Stream("terminal size unavailable")
        }
    }
}

/// Whether a launcher can request a fullscreen splash. A plain prompt
/// does not prevent an explicit splash on a capable terminal.
pub fn splash_supported() -> bool {
    can_draw(newt_core::FooterMode::Auto)
}

/// Share the decision between the inline banner and the input surface.
/// Pipes never need a terminal probe, even with a forced footer.
pub(crate) fn can_draw(mode: newt_core::FooterMode) -> bool {
    let enabled =
        rich_surface_selected(mode, io::stdin().is_terminal(), io::stdout().is_terminal());
    let size = enabled.then(crossterm::terminal::size).and_then(Result::ok);
    let term = std::env::var("TERM").ok();
    !matches!(
        Presentation::select(enabled, term.as_deref(), size),
        Presentation::Stream(_)
    )
}

#[cfg(test)]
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
            assert!(
                matches!(Presentation::select(enabled, term, size), Stream(reason) if !reason.is_empty())
            );
        }
        for term in [Some("xterm-256color"), Some("screen"), None] {
            for size in [(12, 5), (120, 50)] {
                assert_eq!(Presentation::select(true, term, Some(size)), Docked);
            }
        }
        assert_eq!(Presentation::at_size(19, 8, true), Docked);
        assert_eq!(Presentation::at_size(20, 7, true), Docked);
        assert_eq!(Presentation::at_size(20, 8, true), Framed);
        assert_eq!(Presentation::at_size(80, 24, false), Docked);
    }
}
