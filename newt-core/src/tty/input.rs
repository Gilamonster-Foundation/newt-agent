//! Terminal input shared by foreground editors, prompts and turn watchers.
//! Hold the reader across poll and delivery. A watcher keeps both the reader
//! and the arbiter's permit until it has resolved a split escape sequence.

use crossterm::event::{self, Event};
use std::io;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

static READER: Mutex<()> = Mutex::new(());

#[cfg(all(unix, crossterm_keyboard_query))]
pub(super) mod keyboard;

/// Scoped keyboard flags for the Rich editor. Lean and protocol surfaces
/// never request this guard. Stock crossterm retains its legacy key handling.
pub struct KeyboardGuard {
    #[cfg(all(unix, crossterm_keyboard_query))]
    _lease: Option<keyboard::Lease>,
}

impl KeyboardGuard {
    /// Start detection once at terminal acquisition. Does not wait for a reply.
    #[must_use]
    pub fn enter() -> Self {
        Self {
            #[cfg(all(unix, crossterm_keyboard_query))]
            _lease: keyboard::acquire(),
        }
    }
}

/// Current keyboard tier, or that of the last per-turn Rich editor.
#[must_use]
pub fn keyboard_tier() -> &'static str {
    #[cfg(all(unix, crossterm_keyboard_query))]
    {
        keyboard::tier()
    }
    #[cfg(not(all(unix, crossterm_keyboard_query)))]
    {
        "legacy"
    }
}

fn acquire() -> MutexGuard<'static, ()> {
    READER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Block for an event in a foreground editor.
pub fn read() -> io::Result<Event> {
    let _owner = acquire();
    #[cfg(all(unix, crossterm_keyboard_query))]
    while keyboard::pending() {
        if let Some(event) = keyboard::poll(keyboard::REPLY_WINDOW)? {
            return Ok(event);
        }
    }
    event::read()
}

/// Wait for an event or return to a foreground redraw loop.
pub fn next(timeout: Duration) -> io::Result<Option<Event>> {
    let _owner = acquire();
    receive(timeout)
}

fn receive(timeout: Duration) -> io::Result<Option<Event>> {
    #[cfg(all(unix, crossterm_keyboard_query))]
    let timeout = if keyboard::pending() {
        let start = std::time::Instant::now();
        if let Some(event) = keyboard::poll(timeout)? {
            return Ok(Some(event));
        }
        if keyboard::pending() {
            return Ok(None);
        }
        timeout.saturating_sub(start.elapsed())
    } else {
        timeout
    };
    if event::poll(timeout)? {
        event::read().map(Some)
    } else {
        Ok(None)
    }
}

#[cfg(unix)]
pub use unix::{watch, Watch};

#[cfg(unix)]
mod unix {
    use super::*;
    use crate::tty::{try_watch_stdin, WatcherStdinGuard};
    use std::os::fd::RawFd;
    use std::sync::TryLockError;

    /// One exclusive input turn. The presenter consumes decoded events
    /// while the underlying turn watcher receives exact keyboard bytes.
    pub struct Watch {
        _reader: MutexGuard<'static, ()>,
        _permit: WatcherStdinGuard,
    }

    /// Yield to queued prompts and to any foreground reader. Never wait
    /// behind a blocking editor while holding the arbiter's permit.
    pub fn watch() -> Option<Watch> {
        let permit = try_watch_stdin()?;
        let reader = match READER.try_lock() {
            Ok(reader) => reader,
            Err(TryLockError::WouldBlock) => return None,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
        };
        Some(Watch {
            _reader: reader,
            _permit: permit,
        })
    }

    impl Watch {
        /// Return one decoded event without releasing ownership between
        /// successive keys in a burst.
        pub fn next(&self, timeout: Duration) -> io::Result<Option<Event>> {
            receive(timeout)
        }

        /// Wake on input or on new presenter output. Cursor queries can
        /// leave a decoded key queued after the kernel buffer empties.
        pub fn ready(&self, output: RawFd, timeout: Duration) -> io::Result<bool> {
            let mut fds = [libc::STDIN_FILENO, output].map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            let timeout = timeout.as_millis().min(i32::MAX as u128) as i32;
            // SAFETY: both entries are initialized for the duration of poll.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
            if fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "terminal input closed",
                ));
            }
            if ready > 0 && fds[0].revents & libc::POLLIN != 0 {
                return Ok(true);
            }
            #[cfg(crossterm_keyboard_query)]
            if keyboard::pending() {
                // Service the deadline even on a silent terminal.
                return Ok(true);
            }
            event::poll(Duration::ZERO)
        }

        /// Poll the byte-oriented source for a turn or its escape grace.
        pub fn poll_bytes(&self, fd: RawFd, timeout_ms: i32) -> (i32, libc::c_short) {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll writes to one initialized descriptor slot.
            let n = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            (n, pfd.revents)
        }

        /// Read exactly the bytes available to the interrupt decoder.
        pub fn read_bytes(&self, fd: RawFd, buf: &mut [u8]) -> isize {
            // SAFETY: read is bounded by the length of the borrowed slice.
            unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// #1416. A raw watcher must neither race an editor nor retain
        /// stdin while that editor is waiting for its next event.
        #[serial_test::serial(tty_arbiter)]
        #[test]
        fn an_active_reader_defers_the_watcher_and_returns_the_permit() {
            let owner = acquire();
            assert!(watch().is_none());
            assert!(try_watch_stdin().is_some());
            drop(owner);
            let watch = watch().expect("idle input");
            assert!(try_watch_stdin().is_none());
            drop(watch);
            assert!(try_watch_stdin().is_some());
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 08:03 EST | Date: 2026-12-26
