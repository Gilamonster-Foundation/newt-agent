//! **Self-contained terminal-line primitives** extracted from `newt_core::tty`.
//!
//! This crate holds only the tty building blocks that do not depend on
//! newt-core (no markup, lifecycle, progress, or config surface):
//!
//! - [`width`] — the ONE display-column measurement model (`ch_width`,
//!   `str_width`, `wrap_line`).
//! - [`caps`] — the ONE terminal-line ownership gate (`LineCaps`,
//!   `protocol_mode`, `enter_protocol_mode`).
//! - [`frames`] — the ONE braille spinner frame set and [`format_spinner`].
//!
//! The entangled adapters (the arbiter, modal prompts, the progress sink,
//! theming, widgets, raw mode) stay in `newt_core::tty`, which depends on this
//! crate and re-exports these modules so every `newt_core::tty::*` call site
//! keeps working unchanged.

pub mod caps;
pub mod frames;
pub mod host_output;
pub mod width;

pub use caps::{enter_protocol_mode, protocol_mode, LineCaps};
pub use frames::{format_spinner, SPINNER_FRAMES};
pub use host_output::{
    host_output, scoped_host_output, stderr, stdout, HostOutput, HostOutputGuard, TurnOutput,
};
pub use width::{ch_width, str_width, wrap_line};
