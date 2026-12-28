//! **The one raw-mode guard** — save the terminal's mode, restore exactly it.
//!
//! Promoted out of `tty::modal` by C2b (#1891), where it had been private
//! since #1770. It is a tty primitive rather than a modal detail, and the
//! second surface that needed it (the RichTUI interaction frame) had already
//! reached for `crossterm::terminal::enable_raw_mode` and inherited the exact
//! bug this type exists to avoid.
//!
//! # Why not `crossterm::terminal::enable_raw_mode`
//!
//! **crossterm keeps ONE process-global "mode prior to raw" and makes a
//! second `enable_raw_mode` a no-op while it is set.** Two consequences, and
//! both have bitten this repo:
//!
//! - **The inner enter does nothing.** Under the cockpit (#1669) the terminal
//!   thread already owns raw mode, so a modal's request was a no-op while
//!   `StdinToken::acquire` had just put the tty in canonical+echo. Keys were
//!   line-buffered until Enter and echoed by the kernel over the editor row —
//!   a prompt that looked hung.
//! - **The inner drop restores GLOBALLY.** A frame opened over a frame hands
//!   the terminal back when the INNER one closes, while the outer is still
//!   drawn. That is the mirror failure, and
//!   `interaction_view_pty_test::a_nested_frame_does_not_restore_the_terminal_early`
//!   caught the RichTUI frame doing exactly it (C2b, #1891).
//!
//! Raw editors, the interrupt watcher and line-oriented prompts all use
//! the same guard. Each guard restores the exact settings it inherited.
//!
//! # Restoration is a `Drop` obligation
//!
//! Never happy-path cleanup. A `disable_raw_mode()` statement after a loop is
//! reached by an error return and skipped by a panic, which leaves an
//! operator in a shell that no longer echoes (see #1889 for a live instance).

use std::io;

// Crossterm has one global raw mode without a nesting count. The outer
// guard remembers whether it actually changed that mode.
#[cfg(not(unix))]
static RAW_OWNERS: std::sync::Mutex<(usize, bool)> = std::sync::Mutex::new((0, false));

/// A scoped terminal mode. Drop restores the inherited settings.
///
/// Composes under nesting: each guard restores what it found, so an inner
/// guard dropping inside an outer one restores to raw rather than to cooked.
pub struct RawModeGuard {
    #[cfg(unix)]
    prev: Option<libc::termios>,
    // Release a borrowed keyboard only after Drop restores termios.
    #[cfg(all(unix, crossterm_keyboard_query))]
    _keyboard: Option<super::input::keyboard::Loan>,
}

impl RawModeGuard {
    /// Temporarily lend the terminal with the exact mode this owner inherited.
    /// The returned guard restores the current mode when the borrower exits.
    /// The borrow keeps this owner alive until that suspension has dropped.
    ///
    /// # Errors
    ///
    /// Reading or restoring stdin's terminal settings failed.
    #[cfg(unix)]
    pub fn suspend(&self) -> io::Result<impl Drop + '_> {
        let saved = self
            .prev
            .as_ref()
            .expect("a live guard retains its snapshot");
        Self::lend(|mode| *mode = *saved)
    }

    #[cfg(unix)]
    fn lend(apply: impl FnOnce(&mut libc::termios)) -> io::Result<Self> {
        #[cfg(crossterm_keyboard_query)]
        {
            let loan = super::input::keyboard::lend();
            let mut guard = Self::change(apply)?;
            guard._keyboard = loan;
            Ok(guard)
        }
        #[cfg(not(crossterm_keyboard_query))]
        Self::change(apply)
    }

    #[cfg(unix)]
    fn change(apply: impl FnOnce(&mut libc::termios)) -> io::Result<Self> {
        let fd = libc::STDIN_FILENO;
        // SAFETY: capture stdin into an initialized buffer and install a
        // modified copy. A successful change always has exactly one owner.
        let mut previous = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut previous) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut next = previous;
        apply(&mut next);
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &next) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            prev: Some(previous),
            #[cfg(crossterm_keyboard_query)]
            _keyboard: None,
        })
    }

    /// Receive each key including Ctrl+C as a byte. Keep the inherited
    /// output translation so normal turn output still starts on fresh lines.
    ///
    /// # Errors
    ///
    /// Reading or updating stdin's terminal settings failed.
    #[cfg(unix)]
    pub fn cbreak() -> io::Result<Self> {
        Self::change(|mode| {
            mode.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
            mode.c_cc[libc::VMIN] = 0;
            mode.c_cc[libc::VTIME] = 0;
        })
    }

    /// A line-oriented prompt may nest inside a cbreak turn. Preserve the
    /// signal policy and restore the parent before releasing stdin.
    #[cfg(unix)]
    pub(super) fn prompt() -> io::Result<Self> {
        Self::lend(|mode| {
            mode.c_lflag |= libc::ICANON | libc::ECHO;
            mode.c_cc[libc::VMIN] = 1;
            mode.c_cc[libc::VTIME] = 0;
        })
    }

    /// Take raw mode, remembering what to put back.
    ///
    /// # Errors
    ///
    /// The termios round-trip failed — most often because the fd is not a
    /// terminal.
    pub fn enter() -> io::Result<Self> {
        #[cfg(unix)]
        {
            // SAFETY: the callback receives a copy of stdin's actual mode.
            Self::change(|mode| unsafe { libc::cfmakeraw(mode) })
        }
        #[cfg(not(unix))]
        {
            let mut owners = RAW_OWNERS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if owners.0 == 0 {
                owners.1 = !crossterm::terminal::is_raw_mode_enabled()?;
                if owners.1 {
                    crossterm::terminal::enable_raw_mode()?;
                }
            }
            owners.0 += 1;
            Ok(Self {})
        }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(prev) = self.prev.take() {
            // SAFETY: restoring the termios captured in `enter`.
            unsafe {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &prev);
            }
        }
        #[cfg(not(unix))]
        {
            let mut owners = RAW_OWNERS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            owners.0 -= 1;
            if owners.0 == 0 && owners.1 {
                let _ = crossterm::terminal::disable_raw_mode();
            }
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 08:03 EST | Date: 2026-12-26
