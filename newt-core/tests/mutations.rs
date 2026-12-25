//! #3831. Run each test and its known defect in a disposable workspace.
//! Broken builds and empty test filters fail the gate.

#[path = "common/mutation_table.rs"]
mod table;

use std::fs;
use std::path::Path;
use std::process::Command;
use table::{Mutation, MUTATIONS};

fn copy_workspace(root: &Path, dest: &Path) {
    let files = Command::new("git")
        .current_dir(root)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output()
        .expect("list workspace files");
    assert!(
        files.status.success(),
        "{}",
        String::from_utf8_lossy(&files.stderr)
    );
    for name in files
        .stdout
        .split(|byte| *byte == 0)
        .filter(|s| !s.is_empty())
    {
        let relative = Path::new(std::str::from_utf8(name).expect("workspace path"));
        let src = root.join(relative);
        if !src.symlink_metadata().is_ok_and(|m| m.is_file()) {
            continue;
        }
        let target = dest.join(relative);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(&src, &target).unwrap_or_else(|e| panic!("copy {src:?}: {e}"));
    }
}

fn check(workspace: &Path, mutation: &Mutation, expect_red: bool) {
    let package = mutation.file.split('/').next().unwrap();
    let name = mutation.expect_red;
    let result = Command::new(env!("CARGO"))
        .current_dir(workspace)
        .env("CARGO_TARGET_DIR", workspace.join("target"))
        .env("CARGO_TERM_COLOR", "never")
        .args([
            "test", "--locked", "-p", package, "--lib", name, "--", "--format", "pretty",
        ])
        .output()
        .expect("run guard");
    let stdout = String::from_utf8_lossy(&result.stdout);
    let expected = if expect_red { "FAILED" } else { "ok" };
    let count = stdout
        .lines()
        .filter(|line| {
            line.starts_with("test ") && line.ends_with(&format!("::{name} ... {expected}"))
        })
        .count();
    assert!(
        result.status.code() == Some(if expect_red { 101 } else { 0 })
            && count == 1
            && stdout.lines().any(|line| line == "running 1 test"),
        "{}: expected exactly {name} to be {expected}\n{stdout}\n{}",
        mutation.defect,
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
#[ignore = "just mutations builds and edits a private workspace copy"]
fn every_defect_turns_its_guard_red() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let copy = tempfile::tempdir().unwrap();
    let workspace = copy.path();
    copy_workspace(root, workspace);
    for mutation in MUTATIONS {
        let path = workspace.join(mutation.file);
        let clean = fs::read_to_string(&path).unwrap();
        assert_eq!(
            clean.matches(mutation.from).count(),
            1,
            "stale edit for {}",
            mutation.defect
        );
        eprintln!("Checking {}", mutation.expect_red);
        check(workspace, mutation, false);
        fs::write(&path, clean.replacen(mutation.from, mutation.to, 1)).unwrap();
        check(workspace, mutation, true);
        fs::write(&path, clean).unwrap();
        eprintln!("Caught {}", mutation.defect);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:48 EST | Date: 2026-12-25
