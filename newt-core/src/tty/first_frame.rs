//! Hand the first activity frame to the animated renderer.
//!
//! A session can give immediate feedback before a provider starts its
//! spinner. Both draws share the same ephemeral row and prompt registration.
//! A weak reference lets the next renderer find the row without keeping it
//! alive if the session exits early.

use super::arbiter::{LineWriter, Sink};
use super::caps::{protocol_mode, LineCaps};
use super::row::EphemeralRow;
use std::io;
use std::sync::{Arc, Mutex, PoisonError, Weak};

static PENDING: Mutex<Weak<FirstFrame>> = Mutex::new(Weak::new());

pub(super) struct FirstFrame {
    sink: Sink,
    row: Mutex<Option<Arc<EphemeralRow>>>,
}

impl FirstFrame {
    pub(super) fn show(
        caps: LineCaps,
        sink: Sink,
        draw: impl FnOnce(&mut LineWriter<'_>) -> io::Result<()>,
    ) -> Option<Arc<Self>> {
        let row = EphemeralRow::acquire(caps, sink)?;
        row.paint(draw);
        let first = Arc::new(Self {
            sink,
            row: Mutex::new(Some(row)),
        });
        *PENDING.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&first);
        Some(first)
    }

    /// A renderer with different capabilities or a different destination
    /// cannot take this line. The ordinary lease path applies to it.
    pub(super) fn adopt(caps: LineCaps, sink: Sink) -> Option<Arc<EphemeralRow>> {
        if !super::progress_sink::may_render(caps, protocol_mode()) {
            return None;
        }
        let first = PENDING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .upgrade()?;
        if first.sink != sink {
            return None;
        }
        let mut row = first.row.lock().unwrap_or_else(PoisonError::into_inner);
        row.take()
    }
}

impl Drop for FirstFrame {
    fn drop(&mut self) {
        // A renderer that took the row now owns its erase. Otherwise even
        // an early return or unwind must remove this first frame.
        if let Some(row) = self
            .row
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            row.finish(|_| {});
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tty::{Terminal, TerminalProgressSink};

    /// #1408. A second lease would time out on the first. The renderer
    /// takes the original row, and dropping the old guard leaves it live.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    fn the_renderer_takes_the_first_frame_exactly_once() {
        let first = FirstFrame::show(LineCaps::Own, Sink::Stdout, |_| Ok(())).unwrap();
        let original = Arc::downgrade(first.row.lock().unwrap().as_ref().unwrap());
        assert!(FirstFrame::adopt(LineCaps::None, Sink::Stdout).is_none());
        assert!(FirstFrame::adopt(LineCaps::Own, Sink::Stderr).is_none());
        let renderer = TerminalProgressSink::animating(LineCaps::Own, Sink::Stdout, false).unwrap();
        assert!(Weak::ptr_eq(
            &original,
            &Arc::downgrade(renderer.row().unwrap())
        ));
        assert!(FirstFrame::adopt(LineCaps::Own, Sink::Stdout).is_none());
        drop(first);
        assert!(!renderer.row().unwrap().is_finished());
        drop(renderer);
        assert!(original.upgrade().is_none());
    }

    /// #1408. An early exit before the renderer starts must give the row
    /// back, and a pipe must never run the paint callback.
    #[test]
    #[serial_test::serial(tty_arbiter)]
    fn an_unclaimed_frame_releases_the_line_and_a_pipe_draws_nothing() {
        assert!(
            FirstFrame::show(LineCaps::None, Sink::Stdout, |_| panic!("piped paint")).is_none()
        );
        let first = FirstFrame::show(LineCaps::Own, Sink::Stdout, |_| Ok(())).unwrap();
        let original = Arc::clone(first.row.lock().unwrap().as_ref().unwrap());
        drop(first);
        assert!(original.is_finished());
        drop(original);
        assert!(Terminal::lease_with_caps(LineCaps::Own, Sink::Stdout).is_some());
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 13:04 EST | Date: 2026-12-25
