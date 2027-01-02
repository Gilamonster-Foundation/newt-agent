//! A program that embeds newt names the agent (#4039). `NEWT_BRAND_NAME` is read
//! for the whole process, so the renamed half has this test binary to itself:
//! no test here may expect the name "newt" from the library.

use std::path::Path;

#[test]
fn a_hosts_name_reaches_the_prompt_the_chat_label_and_the_summary_note() {
    // SAFETY: the other test in this binary does not read the environment.
    unsafe { std::env::set_var("NEWT_BRAND_NAME", "gila") };

    let soul = newt_core::prompt_components::default_soul(&|_| true);
    assert!(soul.starts_with("You are gila, a free"), "{soul}");
    assert_eq!(
        newt_core::agentic::newt_line("ready", false, true),
        "gila >  ready"
    );
    let summary = newt_core::agentic::wrap_internal_summary("so far");
    assert!(summary.contains("This is Gila's OWN summary"), "{summary}");
    assert_eq!(
        newt_core::build_info::name_the_agent("{Agent} asks; {agent} waits"),
        "Gila asks; gila waits"
    );
}

/// Strings that say "newt" and mean it: newt's own commands and setup screens,
/// stored formats, protocol ids, and text about a newt program. `(file, uses)`.
const MEANT: &[(&str, usize)] = &[
    ("newt-core/src/agentic/observed_report/review.rs", 1),
    ("newt-core/src/agentic/transcript.rs", 1),
    ("newt-core/src/agentic/user_tools/run.rs", 1),
    ("newt-core/src/build_info.rs", 1),
    ("newt-core/src/config/dropin.rs", 1),
    ("newt-core/src/config/retired.rs", 1),
    ("newt-core/src/confined_exec/executor.rs", 2),
    ("newt-core/src/memory.rs", 2),
    ("newt-core/src/settings.rs", 2),
    ("newt-core/src/store/schema.rs", 2),
    ("newt-core/src/tty/theme.rs", 1),
    ("newt-tui/src/brand.rs", 1),
    ("newt-tui/src/cockpit/presenter_prompts.rs", 6),
    ("newt-tui/src/cockpit/session/banner.rs", 1),
    ("newt-tui/src/help.rs", 1),
    ("newt-tui/src/herdr/protocol.rs", 1),
    ("newt-tui/src/herdr/transport.rs", 2),
    ("newt-tui/src/setup/mod.rs", 1),
    ("newt-tui/src/slash_registry.rs", 1),
    ("newt-tui/src/wizard.rs", 1),
];

/// Prose that means "the agent" uses `build_info::agent_name`. A use this test
/// finds is either that, or belongs in [`MEANT`]. Lower a count when one goes.
#[test]
fn prose_does_not_call_the_agent_newt() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let literal = regex::Regex::new(r##"(?s)r#"(.*?)"#|"((?:[^"\\]|\\.)*)""##).unwrap();
    // A command (`newt models pull`), a path, a crate or a key is not a name.
    let name = regex::Regex::new(r"(^|[^\w./~\-:$`])[Nn]ewt(\.?$|\.?[^\w/\-.:=])").unwrap();
    let command = regex::Regex::new(COMMAND).unwrap();
    let comment = regex::Regex::new(r"(?m)^\s*//.*$").unwrap();
    let mut found = Vec::new();
    for dir in ["newt-core/src", "newt-tui/src"] {
        for path in rust_files(&root.join(dir)) {
            let text = std::fs::read_to_string(&path).unwrap();
            let text = text.split("\n#[cfg(test)]\nmod ").next().unwrap();
            let text = comment.replace_all(text, "");
            let uses = literal
                .captures_iter(&text)
                .filter_map(|c| c.get(1).or_else(|| c.get(2)))
                .map(|body| {
                    name.find_iter(&command.replace_all(body.as_str(), ""))
                        .count()
                })
                .sum::<usize>();
            if uses > 0 {
                let file = path.strip_prefix(&root).unwrap();
                found.push((file.to_str().unwrap().replace('\\', "/"), uses));
            }
        }
    }
    found.sort();
    let meant: Vec<_> = MEANT.iter().map(|(f, n)| ((*f).to_string(), *n)).collect();
    assert_eq!(
        found, meant,
        "a string names the agent \"newt\" (left); use build_info::agent_name, or list it in MEANT"
    );
}

/// `newt` followed by one of its subcommands or a flag.
const COMMAND: &str = r"\bnewt (--\S+|acp|adopt|auth|backends?|code|config|dgx|dock|doctor|eval|flock|grants|headless|help|identity|index|init|key|login|mcp|models|ocap|probe|providers|resume|sessions|setup|skills|solve|summarizer|tune|tuning|web|worker)\b";

fn rust_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let named = path.file_name().unwrap().to_string_lossy().into_owned();
        if named.contains("test") {
            continue;
        }
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if named.ends_with(".rs") {
            files.push(path);
        }
    }
    files
}
