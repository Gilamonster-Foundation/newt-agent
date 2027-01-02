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
//!
//! Planners do not always write that line. Asked for it by the skill, a 35B
//! planner wrote it in two first plans of five; in another it wrote its own
//! form, and kept it when told to change it:
//!
//! ```text
//! Move generation-probe cluster (read_body, GenerationCheck) into new module generation
//! ```
//!
//! So that form is read too. It names no source file; the file is the one
//! whose top level declares the items.

use std::path::Path;

/// One mechanical move: named top-level items of `source` into its new child
/// module `module`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    /// The Rust file the items leave, relative to the workspace. `None` when
    /// the step did not say: it is then the one file that declares them.
    pub source: Option<String>,
    /// The child module of `source` they go to. It must be new.
    pub module: String,
    /// The items, by name. A type's name takes every `impl` for it.
    pub items: Vec<String>,
}

const NAME: fn(char) -> bool = |c| c.is_ascii_alphanumeric() || c == '_';

/// Words a sentence puts between `into` and the name of what it moves into.
const FILLER: &[&str] = &[
    "a",
    "an",
    "the",
    "new",
    "its",
    "own",
    "child",
    "module",
    "submodule",
    "file",
];

/// The module a word names: `generation`, or the stem of `probe/generation.rs`.
fn module_of(word: &str) -> Option<String> {
    let stem = Path::new(word).file_stem()?.to_str()?;
    (!stem.is_empty()
        && stem
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
    .then(|| stem.to_string())
}

/// The item one piece of a list names, and whether the list ends with it. A
/// piece is a name, alone or with a remark that cannot be taken for another
/// name: `Probe`, `Probe + its impls`, `Probe (the wire type)`, `Probe.`
fn named(piece: &str) -> Option<(String, bool)> {
    let piece = piece.trim().trim_start_matches('`');
    let name: String = piece.chars().take_while(|c| NAME(*c)).collect();
    let rest = piece[name.len()..].trim_start_matches('`').trim_start();
    if name.is_empty() {
        return None;
    }
    match rest.chars().next() {
        None => Some((name, false)),
        Some('+') => Some((name, rest.contains(". ") || rest.ends_with('.'))),
        // A remark may also follow a dash: `tests -- with its fixtures`.
        Some('(' | '.' | ';' | '-' | '\u{2013}' | '\u{2014}') => Some((name, true)),
        _ => None,
    }
}

/// The names `text` lists, when it starts with a list. A sentence may stand
/// before it and end in a colon (`the wire cluster (lines 152-556): A, B`),
/// and a remark may follow it (`A, B (the wire types: both of them)`), so the
/// list is read from the first place a name stands.
fn list(text: &str) -> Vec<String> {
    let mut from = Some(text);
    while let Some(text) = from {
        let mut items = Vec::new();
        for piece in text.split(',') {
            let Some((name, last)) = named(piece) else {
                break;
            };
            items.push(name);
            if last {
                break;
            }
        }
        if !items.is_empty() {
            return items;
        }
        from = text.split_once(": ").map(|(_, rest)| rest);
    }
    Vec::new()
}

/// The move `task` asks the harness to carry out, when it names one: the
/// `MOVE` line, or a sentence that lists the items in parentheses and says
/// where they go `into`.
#[must_use]
pub fn directive(task: &str) -> Option<Move> {
    exact(task).or_else(|| spoken(task))
}

/// `Move the probe cluster (a, B + its impls, c) into new module wire`. Only
/// a step that says it moves code is read this way, and a host that finds
/// none of the names in the tree leaves the step to a coder.
fn spoken(task: &str) -> Option<Move> {
    if !super::copied::moves_code(task) {
        return None;
    }
    let (listed, destination) = match task.split_once('(') {
        Some((before, rest)) => {
            let (listed, after) = rest.split_once(')')?;
            // The destination stands right beside the list, before it or
            // after it. A step that holds two moves pairs neither list with
            // the other's module.
            let destination = match after.trim_start().strip_prefix("into ") {
                Some(destination) => destination,
                None => before.rsplit_once(" into ")?.1,
            };
            (listed, destination)
        }
        // No parentheses: `… into new module wire: A, B, C`.
        None => {
            let (_, destination) = task.split_once(" into ")?;
            (destination.split_once(':')?.1, destination)
        }
    };
    let items = list(listed);
    let plain = |word: &str| {
        word.trim_matches(|c: char| !(NAME(c) || c == '/' || c == '.'))
            .trim_end_matches('.')
            .to_string()
    };
    let module = destination
        .split_whitespace()
        .map(plain)
        .find(|word| !FILLER.contains(&word.as_str()))
        .as_deref()
        .and_then(module_of)?;
    let source = task.split_whitespace().map(plain).find(|word| {
        word.ends_with(".rs")
            && word.contains('/')
            && module_of(word).as_deref() != Some(module.as_str())
    });
    (!items.is_empty()).then_some(Move {
        source,
        module,
        items,
    })
}

/// The `MOVE <source> => <module>: <items>` line.
///
/// Forgiving about what a model writes around the three parts: backticks, an
/// `->` or the word `into` for the arrow, and a file name where a module name
/// is meant (`probe/generation.rs` is the module `generation`).
fn exact(task: &str) -> Option<Move> {
    let rest = task.split("MOVE ").nth(1)?;
    let line = rest.lines().next()?;
    let (head, names) = line.split_once(':')?;
    let (source, module) = ["=>", "->", " into "]
        .iter()
        .find_map(|arrow| head.split_once(arrow))?;
    let plain = |text: &str| text.trim().trim_matches('`').trim().to_string();
    let (source, module) = (plain(source), module_of(&plain(module))?);
    let items = list(names);
    (source.ends_with(".rs") && !items.is_empty()).then_some(Move {
        source: Some(source),
        module,
        items,
    })
}

/// Whether this build can carry a move out. A host that can't leaves the step
/// to a coder.
pub const CAN_MOVE: bool = cfg!(all(feature = "ast", feature = "confine"));

/// Carry `mv` out on the files of the checkout at `dir`. Returns the new
/// file's path, relative to `dir`, or `None` when the step named no source
/// file and no file declares any of its items: it was not such a move.
///
/// # Errors
/// When the move is refused or a file could not be read or written; the
/// checkout is then as it was. Always, in a build without the Rust parser.
pub fn apply(dir: &Path, mv: &Move) -> Result<Option<String>, String> {
    #[cfg(all(feature = "ast", feature = "confine"))]
    {
        use crate::agentic::tools::move_from::items;
        // A planner often writes the file's name without its directories:
        // the file is then the one that declares the items, if it is so named.
        let source = match &mv.source {
            Some(source) if dir.join(source).is_file() => source.clone(),
            named => match (items::locate(dir, &mv.items)?, named) {
                (Some(found), None) => found,
                (Some(found), Some(named)) if found.ends_with(named.as_str()) => found,
                (Some(found), Some(named)) => {
                    return Err(format!(
                        "there is no file `{named}`; `{found}` declares these items"
                    ))
                }
                (None, Some(named)) => return Err(format!("there is no file `{named}`")),
                (None, None) => return Ok(None),
            },
        };
        items::move_items(dir, &source, &mv.module, &mv.items).map(Some)
    }
    #[cfg(not(all(feature = "ast", feature = "confine")))]
    {
        let _ = (dir, mv);
        Err(crate::build_info::name_the_agent(
            "this build of {agent} has no Rust parser, so it cannot move code",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mv(source: &str, module: &str, items: &[&str]) -> Option<Move> {
        Some(Move {
            source: (!source.is_empty()).then(|| source.to_string()),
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
                "MOVE src/a/mod.rs into helpers: one, two",
                mv("src/a/mod.rs", "helpers", &["one", "two"]),
            ),
            // A live step: words after a dash, with a colon among them.
            (
                "Move the inline test module into its own file. MOVE src/verify.rs => tests: tests -- with verify: cargo check -p newt-core --tests",
                mv("src/verify.rs", "tests", &["tests"]),
            ),
            // A live step: a remark after the list, holding commas and a colon.
            (
                "MOVE newt-core/src/probe.rs => wire: BackendApi, api_for, VllmApi, auth_rejection (the request-building cluster: the BackendApi trait, api_for dispatch, and auth_rejection; plus their adjacent unit tests at lines 561-661). Verify: cargo check -p newt-core --tests",
                mv("newt-core/src/probe.rs", "wire", &["BackendApi", "api_for", "VllmApi", "auth_rejection"]),
            ),
            // A live step: a sentence before the list, and pieces that say more than a name.
            (
                "MOVE newt-core/src/probe.rs => llamacpp: move the fingerprint cluster to a new module (lines ~882–1390): AnthropicEffort + wire_key, ORDER, LlamaCppLaunch + flag, warm. Wire `mod llamacpp;` + `pub use` re-exports. (It failed before; the full path works.)",
                mv("newt-core/src/probe.rs", "llamacpp", &["AnthropicEffort", "ORDER", "LlamaCppLaunch", "warm"]),
            ),
        ] {
            assert_eq!(directive(task), want, "{task}");
        }
    }

    /// #3383: the sentence a planner writes unprompted is a move too. These
    /// are the step texts of two live plans.
    #[test]
    fn reads_the_sentence_a_planner_writes() {
        for (task, want) in [
            (
                "Move generation-probe cluster (MAX_BODY, read_body, GenerationCheck) into new module generation_probe, re-exported from backend_probe",
                mv("", "generation_probe", &["MAX_BODY", "read_body", "GenerationCheck"]),
            ),
            (
                "Move BackendApi impls + fetcher cluster (maybe_bearer, OllamaApi, VllmApi + their impl BackendApi blocks, fetch_ollama_ps) into new module backend_api",
                mv("", "backend_api", &["maybe_bearer", "OllamaApi", "VllmApi", "fetch_ollama_ps"]),
            ),
            (
                "Step 1 — extract generation-probe helpers into backend_generation.rs (move lines 153–425: read_body, auth_rejection). New file beside newt-core/src/backend_probe.rs.",
                mv("newt-core/src/backend_probe.rs", "backend_generation", &["read_body", "auth_rejection"]),
            ),
        ] {
            assert_eq!(directive(task), want, "{task}");
        }
        // Live: the list follows the module after a colon, with no parentheses.
        assert_eq!(
            directive(
                "Extract the interpolation cluster into new module interpolation: InterpToken, \
                 is_env_identifier, classify_token"
            ),
            mv(
                "",
                "interpolation",
                &["InterpToken", "is_env_identifier", "classify_token"]
            )
        );
        // A step that moves nothing is never read this way.
        assert_eq!(
            directive("Wire the client (see issue 12) into module retry"),
            None
        );
        // Nor is a live step that held two moves: its first list is not
        // paired with its second destination.
        assert_eq!(
            directive(
                "Create src/adopt.rs and move the adoption cluster (Served, adopt). Wire it. \
                 Also move the helpers (parse_a, parse_b) into src/window.rs"
            ),
            None
        );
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
            // Live: the parentheses held a remark, not a list.
            "Step 1 — extract the probe helpers into generation.rs (pure code motion, no retyping)",
            "MOVE src/probe.rs => generation: the helpers and their tests",
        ] {
            assert_eq!(directive(task), None, "{task}");
        }
    }
}
