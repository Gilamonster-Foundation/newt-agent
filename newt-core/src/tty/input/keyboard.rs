//! Keyboard enhancement is owned by the outer Rich editor. The terminal can
//! answer while the editor is already drawing. The existing event pump reads
//! the reply, so typing ahead never races a separate reader.

use crossterm::event::{
    Event, KeyboardEnhancementFlags, KeyboardQuery, KeyboardReply, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::ExecutableCommand;
use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::os::fd::AsFd;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// A ceiling for a silent or truncated reply, never a delay before drawing.
pub(super) const REPLY_WINDOW: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tier {
    Kitty,
    ModifyOtherKeys,
    Legacy,
}

impl Tier {
    fn name(self) -> &'static str {
        match self {
            Self::Kitty => "kitty",
            Self::ModifyOtherKeys => "modifyOtherKeys",
            Self::Legacy => "legacy",
        }
    }

    fn set(self, output: &mut impl Write, on: bool) -> io::Result<()> {
        match (self, on) {
            (Self::Kitty, true) => {
                output.execute(PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES,
                ))?;
            }
            (Self::Kitty, false) => {
                output.execute(PopKeyboardEnhancementFlags)?;
            }
            (Self::ModifyOtherKeys, enabled) => {
                output.write_all(if enabled {
                    b"\x1b[>4;2m"
                } else {
                    b"\x1b[>4;0m"
                })?;
                output.flush()?;
            }
            (Self::Legacy, _) => {}
        }
        Ok(())
    }
}

struct Keyboard {
    owners: usize,
    loans: usize,
    terminal: File,
    query: Option<KeyboardQuery>,
    expires: Instant,
    tier: Tier,
}

impl Keyboard {
    fn open() -> Option<Self> {
        if super::super::protocol_mode()
            || !io::stdin().is_terminal()
            || !io::stdout().is_terminal()
            || std::env::var("TERM").map_or(true, |term| term.is_empty() || term == "dumb")
        {
            return None;
        }
        // The presenter redirects stdout after taking its terminal. Both
        // enabling the mode and popping it must reach the original device.
        let mut terminal = File::from(io::stdout().as_fd().try_clone_to_owned().ok()?);
        let query = KeyboardQuery::start(&mut terminal).ok()?;
        Some(Self {
            owners: 1,
            loans: 0,
            terminal,
            query: Some(query),
            expires: Instant::now() + REPLY_WINDOW,
            tier: Tier::Legacy,
        })
    }

    fn enable(&mut self) {
        if self.tier.set(&mut self.terminal, true).is_err() {
            self.disable();
            self.tier = Tier::Legacy;
        }
    }

    fn disable(&mut self) {
        let _ = self.tier.set(&mut self.terminal, false);
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        if self.loans == 0 {
            self.disable();
        }
    }
}

struct Stack {
    current: Option<Keyboard>,
    last: Tier,
}

fn stack() -> MutexGuard<'static, Stack> {
    static STACK: Mutex<Stack> = Mutex::new(Stack {
        current: None,
        last: Tier::Legacy,
    });
    STACK.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn tier() -> &'static str {
    let state = stack();
    match &state.current {
        Some(k) if k.loans > 0 => Tier::Legacy.name(),
        Some(k) => k.tier.name(),
        None => state.last.name(),
    }
}

pub(super) struct Lease;

pub(super) fn acquire() -> Option<Lease> {
    let mut state = stack();
    if let Some(active) = &mut state.current {
        active.owners += 1;
    } else {
        state.last = Tier::Legacy;
        state.current = Some(Keyboard::open()?);
    }
    Some(Lease)
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = stack();
        if let Some(active) = &mut state.current {
            active.owners -= 1;
            if active.owners == 0 {
                state.last = active.tier;
                state.current = None;
            }
        }
    }
}

/// A shell or a line-buffered prompt temporarily owns ordinary terminal
/// input. Only the outer loan disables the flags, and only its return may
/// restore them. The terminal is never queried again during this handoff.
pub(in crate::tty) struct Loan;

pub(in crate::tty) fn lend() -> Option<Loan> {
    let mut state = stack();
    let active = state.current.as_mut()?;
    if active.loans == 0 {
        active.query = None;
        active.disable();
    }
    active.loans += 1;
    Some(Loan)
}

impl Drop for Loan {
    fn drop(&mut self) {
        let mut state = stack();
        if let Some(active) = &mut state.current {
            if active.loans != 0 {
                active.loans -= 1;
                if active.loans == 0 {
                    active.enable();
                }
            }
        }
    }
}

pub(super) fn pending() -> bool {
    stack().current.as_ref().is_some_and(|k| k.query.is_some())
}

/// Consume only the recognized responses. Leave ordinary key, resize,
/// mouse and paste events in their original order.
pub(super) fn poll(timeout: Duration) -> io::Result<Option<Event>> {
    let mut state = stack();
    let Some(active) = &mut state.current else {
        return Ok(None);
    };
    let Some(query) = &mut active.query else {
        return Ok(None);
    };
    let wait = timeout.min(active.expires.saturating_duration_since(Instant::now()));
    let mut reply = query.poll(wait)?;
    if reply.is_none() && Instant::now() >= active.expires {
        // A busy render can leave both replies queued when our budget has
        // already expired. A zero-time poll may consume just the flags.
        // Look for the following sentinel without waiting another tick.
        reply = query.poll(Duration::ZERO)?;
    }
    match reply {
        Some(KeyboardReply::Input(event)) => return Ok(Some(event)),
        Some(KeyboardReply::Complete(has_flags)) => {
            active.query = None;
            active.tier = if has_flags {
                Tier::Kitty
            } else {
                Tier::ModifyOtherKeys
            };
            active.enable();
        }
        None if Instant::now() >= active.expires => active.query = None,
        None => {}
    }
    Ok(None)
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 08:03 EST | Date: 2026-12-26
