//! Detect our optional crossterm keyboard query (#1416) and `cursor::position_to` (#3014).
//!
//! The workspace patches crossterm with newt's fork, which adds the query and
//! declares itself through `links = "crossterm_newt_fork"`. A crates.io build gets
//! stock crossterm, which declares nothing, so `PtyCapture::query_cursor` answers
//! `Unsupported` there and the presenter keeps its arithmetic guess.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-check-cfg=cfg(crossterm_keyboard_query)");
    if std::env::var_os("DEP_CROSSTERM_NEWT_FORK_KEYBOARD_QUERY").is_some() {
        println!("cargo:rustc-cfg=crossterm_keyboard_query");
    }
    println!("cargo:rustc-check-cfg=cfg(crossterm_position_to)");
    if std::env::var_os("DEP_CROSSTERM_NEWT_FORK_POSITION_TO").is_some() {
        println!("cargo:rustc-cfg=crossterm_position_to");
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 08:03 EST | Date: 2026-12-26
