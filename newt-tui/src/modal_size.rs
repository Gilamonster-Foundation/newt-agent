//! NewtUI owns modal sizing. The presenter grants the requested rows,
//! keeps inline windows below the transcript and lends operator panels
//! the alternate screen.

#[cfg(test)]
pub(crate) use newtui::layout::FILL;
pub(crate) use newtui::layout::{ModalSize, SizeKey, MIN_ROWS};

#[cfg(test)]
#[path = "modal_size_tests.rs"]
mod tests;
