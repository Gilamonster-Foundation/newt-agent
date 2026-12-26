//! NewtUI owns modal sizing. The presenter grants the requested rows: in
//! the frame of a session with a pinned header, else below the transcript,
//! or on the alternate screen for an operator panel.

#[cfg(test)]
pub(crate) use newtui::layout::FILL;
pub(crate) use newtui::layout::{ModalSize, SizeKey, MIN_ROWS};

#[cfg(test)]
#[path = "modal_size_tests.rs"]
mod tests;
