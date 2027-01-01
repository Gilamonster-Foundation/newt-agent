//! Turn output for a program that embeds newt and draws the terminal itself.
//!
//! A turn prints its progress as it goes. Inside a program that owns the screen
//! those lines land on top of its panes (#4020). While a [`HostOutput`] is
//! installed on a thread, [`stdout`] and [`stderr`] hand it the text instead,
//! and [`LineCaps::detect`](crate::LineCaps::detect) refuses spinners.
//!
//! Per thread, because a process may run turns for several panes at once.

use std::cell::RefCell;
use std::io::{self, Write};
use std::sync::Arc;

/// Receives the text a turn would have printed, in order. It runs on the turn's
/// thread, inside the write, so it must return at once.
#[derive(Clone)]
pub struct HostOutput(Arc<Receive>);

type Receive = dyn Fn(&[u8]) + Send + Sync;

impl HostOutput {
    pub fn new(receive: impl Fn(&[u8]) + Send + Sync + 'static) -> Self {
        Self(Arc::new(receive))
    }
}

impl std::fmt::Debug for HostOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostOutput")
    }
}

thread_local! {
    static HOST: RefCell<Option<HostOutput>> = const { RefCell::new(None) };
}

/// Puts back what the thread had before [`scoped_host_output`].
#[must_use = "terminal output returns when this is dropped"]
pub struct HostOutputGuard {
    previous: Option<HostOutput>,
    _thread_bound: std::marker::PhantomData<*const ()>,
}

impl Drop for HostOutputGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        HOST.with(|slot| *slot.borrow_mut() = previous);
    }
}

/// Send this thread's turn output to `host` until the guard drops. `None` leaves
/// it on the terminal.
pub fn scoped_host_output(host: Option<HostOutput>) -> HostOutputGuard {
    HostOutputGuard {
        previous: HOST.with(|slot| slot.replace(host)),
        _thread_bound: std::marker::PhantomData,
    }
}

/// The receiver installed on this thread, if any.
#[must_use]
pub fn host_output() -> Option<HostOutput> {
    HOST.with(|slot| slot.borrow().clone())
}

/// Where turn output goes: the host, or one of the process's own streams.
pub enum TurnOutput {
    Host(HostOutput),
    Stdout(io::Stdout),
    Stderr(io::Stderr),
}

impl Write for TurnOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Host(host) => {
                (host.0)(bytes);
                Ok(bytes.len())
            }
            Self::Stdout(stream) => stream.write(bytes),
            Self::Stderr(stream) => stream.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Host(_) => Ok(()),
            Self::Stdout(stream) => stream.flush(),
            Self::Stderr(stream) => stream.flush(),
        }
    }
}

/// Standard output for a turn.
#[must_use]
pub fn stdout() -> TurnOutput {
    host_output().map_or_else(|| TurnOutput::Stdout(io::stdout()), TurnOutput::Host)
}

/// Standard error for a turn.
#[must_use]
pub fn stderr() -> TurnOutput {
    host_output().map_or_else(|| TurnOutput::Stderr(io::stderr()), TurnOutput::Host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn recorder() -> (HostOutput, Arc<Mutex<Vec<u8>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let host = HostOutput::new(move |bytes| sink.lock().unwrap().extend_from_slice(bytes));
        (host, seen)
    }

    #[test]
    fn a_host_receives_both_streams_until_the_guard_drops() {
        let (host, seen) = recorder();
        {
            let _guard = scoped_host_output(Some(host));
            writeln!(stdout(), "one").unwrap();
            writeln!(stderr(), "two").unwrap();
            assert_eq!(crate::LineCaps::detect(), crate::LineCaps::None);
        }
        assert!(matches!(stdout(), TurnOutput::Stdout(_)));
        assert!(matches!(stderr(), TurnOutput::Stderr(_)));
        assert_eq!(*seen.lock().unwrap(), b"one\ntwo\n");
    }

    #[test]
    fn another_thread_keeps_its_own_terminal() {
        let (host, _) = recorder();
        let _guard = scoped_host_output(Some(host));
        std::thread::spawn(|| assert!(matches!(stdout(), TurnOutput::Stdout(_))))
            .join()
            .unwrap();
    }
}
