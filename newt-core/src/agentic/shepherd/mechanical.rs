//! A move the planner writes into a step and a program carries out (#3383).
//!
//! Live, every coder asked to move code retyped it: a 273-line move took 44
//! minutes and was refused for rewriting a function on the way. So a step may
//! say exactly what moves, on one line:
//!
//! ```text
//! MOVE newt-core/src/probe.rs => generation: read_body, GenerationCheck
//! ```
//!
//! The harness then moves those items itself, before any coder starts, and
//! judges the result with the step's ordinary gates. A coder is seated only
//! if those gates send the change back.

use std::path::Path;

/// One mechanical move: named top-level items of `source` into its new child
/// module `module`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    /// The Rust file the items leave, relative to the workspace.
    pub source: String,
    /// The child module of `source` they go to. It must be new.
    pub module: String,
    /// The items, by name. A type's name takes every `impl` for it.
    pub items: Vec<String>,
}

const NAME: fn(char) -> bool = |c| c.is_ascii_alphanumeric() || c == '_';

/// The move `task` asks the harness to carry out, when it names one.
///
/// Forgiving about what a model writes around the three parts: backticks, an
/// `->` or the word `into` for the arrow, and a file name where a module name
/// is meant (`probe/generation.rs` is the module `generation`).
#[must_use]
pub fn directive(task: &str) -> Option<Move> {
    let rest = task.split("MOVE ").nth(1)?;
    let line = rest.lines().next()?;
    let (head, names) = line.split_once(':')?;
    let (source, module) = ["=>", "->", " into "]
        .iter()
        .find_map(|arrow| head.split_once(arrow))?;
    let plain = |text: &str| text.trim().trim_matches('`').trim().to_string();
    let (source, module) = (plain(source), plain(module));
    let module = Path::new(&module)
        .file_stem()
        .and_then(|stem| stem.to_str())?
        .to_string();
    // Names end where the list does: at the first piece that is more than a name.
    let mut items = Vec::new();
    for piece in names.split(',') {
        let piece = piece.trim().trim_matches('`');
        let name: String = piece.chars().take_while(|c| NAME(*c)).collect();
        if name.is_empty() {
            break;
        }
        let whole = name.len() == piece.trim_end_matches('.').len();
        items.push(name);
        if !whole {
            break;
        }
    }
    (source.ends_with(".rs") && !module.is_empty() && !items.is_empty()).then_some(Move {
        source,
        module,
        items,
    })
}

/// Carry `mv` out on the files of the checkout at `dir`. Returns the new
/// file's path, relative to `dir`.
///
/// # Errors
/// When the move is refused or a file could not be read or written; the
/// checkout is then as it was. Always, in a build without the Rust parser.
pub fn apply(dir: &Path, mv: &Move) -> Result<String, String> {
    #[cfg(all(feature = "ast", feature = "confine"))]
    {
        crate::agentic::tools::move_from::items::move_items(dir, &mv.source, &mv.module, &mv.items)
    }
    #[cfg(not(all(feature = "ast", feature = "confine")))]
    {
        let _ = (dir, mv);
        Err("this build of newt has no Rust parser, so it cannot move code".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mv(source: &str, module: &str, items: &[&str]) -> Option<Move> {
        Some(Move {
            source: source.into(),
            module: module.into(),
            items: items.iter().map(|i| (*i).to_string()).collect(),
        })
    }

    /// #3383: the line a planner writes is read whatever stands around it.
    #[test]
    fn reads_the_move_a_step_names() {
        for (task, want) in [
            (
                "Step 1. MOVE src/probe.rs => generation: read_body, GenerationCheck, send",
                mv("src/probe.rs", "generation", &["read_body", "GenerationCheck", "send"]),
            ),
            (
                "Extract the wire types.\nMOVE `src/probe.rs` -> `src/probe/wire.rs`: `OllamaApi`, `VllmApi`. Then check.\nverify later",
                mv("src/probe.rs", "wire", &["OllamaApi", "VllmApi"]),
            ),
            (
                "MOVE src/a/mod.rs into helpers: one and two",
                mv("src/a/mod.rs", "helpers", &["one"]),
            ),
        ] {
            assert_eq!(directive(task), want, "{task}");
        }
    }

    /// #3383: a step that only talks about moving is left to a coder.
    #[test]
    fn a_step_without_the_line_names_no_move() {
        for task in [
            "Move the probe helpers into a new module",
            "MOVE the helpers somewhere better",
            "MOVE src/probe.rs => generation",
            "MOVE src/probe.txt => generation: a",
            "MOVE src/probe.rs => generation: ",
        ] {
            assert_eq!(directive(task), None, "{task}");
        }
    }
}
