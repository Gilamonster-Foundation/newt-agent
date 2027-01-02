//! Keep the plan executor and its host independent of retired runners (#3833).
mod common;

use common::{for_each_production_line, production_roots, workspace_root};

#[test]
fn shepherd_runs_flock_tasks() {
    fn is_runner<T: newt_core::agentic::FlockRunner>() {}
    is_runner::<newt_core::agentic::shepherd::ShepherdRunner>();
}

/// A nested host module used to reach back into the old CLI for Git operations.
/// Scan module paths too, so a new checkout or publication helper is covered.
#[test]
fn shepherd_uses_only_the_shared_flock_runner_and_host_helpers() {
    let root = workspace_root();
    let mut violations = Vec::new();
    let mut saw_host = false;
    let mut saw_runner = false;
    for_each_production_line(
        &production_roots(&root),
        &|path| {
            !path
                .strip_prefix(&root)
                .unwrap()
                .components()
                .any(|part| part.as_os_str().to_string_lossy().starts_with("shepherd"))
        },
        &mut |path, code, _| {
            let relative = path.strip_prefix(&root).unwrap();
            saw_host |= relative.ends_with("newt-core/src/agentic/shepherd/worktree_host.rs");
            saw_runner |= relative.ends_with("newt-core/src/agentic/shepherd.rs");
            if code
                .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
                .any(|name| name.starts_with("crew") || name.starts_with("Crew"))
            {
                violations.push(format!("{}: {}", relative.display(), code.trim()));
            }
        },
    );
    assert!(saw_host && saw_runner, "the scan missed a shepherd module");
    assert!(
        violations.is_empty(),
        "legacy dependencies:\n{}",
        violations.join("\n")
    );
}

// Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:54 EST | Date: 2026-12-23
