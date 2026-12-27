//! Session grant lifetimes (#779). A turn is not a session boundary.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

// Each live interactive window gets a distinct generation in this process.
// Zero belongs to callers without a session. Session grants are never saved
// as keys for another process. An explicit promotion mints a new grant.
fn next_generation() -> u64 {
    static NEXT: std::sync::Mutex<u64> = std::sync::Mutex::new(1);
    let mut next = NEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let generation = *next;
    *next = generation
        .checked_add(1)
        .expect("session generation exhausted");
    generation
}

/// An observer can follow revocation but cannot renew or retain authority.
#[derive(Clone, Debug)]
pub struct SessionClock(Arc<AtomicU64>);

impl SessionClock {
    #[must_use]
    pub fn current(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

/// The session owns the only writer. Revoking one grant invalidates previous
/// snapshots. The next mint includes only grants that remain approved.
#[derive(Debug)]
pub struct SessionGeneration(SessionClock);

impl Default for SessionGeneration {
    fn default() -> Self {
        Self(SessionClock(Arc::new(AtomicU64::new(next_generation()))))
    }
}

impl SessionGeneration {
    #[must_use]
    pub fn clock(&self) -> SessionClock {
        self.0.clone()
    }

    #[must_use]
    pub fn current(&self) -> u64 {
        self.0.current()
    }

    pub fn advance(&mut self) {
        self.0 .0.store(next_generation(), Ordering::Release);
    }
}

impl Drop for SessionGeneration {
    fn drop(&mut self) {
        self.advance();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants_are_sticky_until_revocation_or_end() {
        let mut session = SessionGeneration::default();
        let observed = session.clock();
        let first = observed.current();
        assert_ne!(first, 0);
        assert_eq!(observed.current(), first);
        let other = SessionGeneration::default();
        assert_ne!(first, other.current());
        session.advance();
        let second = observed.current();
        assert!(second > first);
        drop(session);
        assert!(observed.current() > second);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:35 EST | Date: 2026-12-25
