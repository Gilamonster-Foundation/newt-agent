//! Regression checks at the retirement boundary (#3584, #3833).
use crate::common;
use predicates::prelude::*;
use serde_json::Value;

pub(super) fn assert_no_delegation_tools(body: &Value) {
    for tool in body["tools"].as_array().unwrap() {
        let name = tool["function"]["name"].as_str().unwrap();
        assert!(!matches!(name, "crew" | "compose_roster"));
    }
}

pub(super) fn assert_no_legacy_member_key(contract: &Value) {
    assert!(contract["effective_config"].get("crew").is_none());
    assert!(contract["receipt"]["features"].get("crew").is_none());
}

/// The old command and feature must fail during argument parsing.
#[test]
fn retired_commands_and_feature_are_not_aliases() {
    common::newt()
        .args(["crew", "--help"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unrecognized subcommand"));
    common::newt()
        .args([
            "headless",
            "--instruction-file",
            "task.md",
            "--require-feature",
            "crew",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid value"));
}

/// Reject retired authority settings before a layer can mask or discard them.
#[test]
fn retired_authority_requires_explicit_migration() {
    for text in ["[crew.clamp]\n", "[crews.review]\nplanner='local'\n"] {
        for project in [false, true] {
            let mut command = common::newt();
            let config = command.config_dir().join("config.toml");
            std::fs::write(&config, if project { "" } else { text }).unwrap();
            if project {
                let dir = command.home().join("project");
                std::fs::create_dir_all(dir.join(".newt")).unwrap();
                std::fs::write(dir.join(".newt/config.toml"), text).unwrap();
                command.current_dir(dir);
            } else {
                command.arg("--config").arg(&config);
            }
            command.arg("config").assert().failure().stderr(
                predicate::str::contains("/flock").and(predicate::str::contains("retired")),
            );
        }
    }
}

/// Per-file definitions once participated even without a main config.
#[test]
fn retired_drop_ins_are_reported_without_overwriting_them() {
    let mut command = common::newt();
    let dir = command.config_dir().join("crews");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("old.toml");
    std::fs::write(&path, "planner='local'").unwrap();
    command
        .arg("config")
        .assert()
        .failure()
        .stderr(predicate::str::contains("old.toml").and(predicate::str::contains("/flock")));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "planner='local'");
}

/// #3833. A project file pinned as the base still owns its adjacent drop-ins.
#[test]
fn project_members_cannot_disappear_when_pinning_the_project_config() {
    for pinned in [false, true] {
        let mut command = common::newt();
        let project = command.home().join("project");
        let config = project.join(".newt/config.toml");
        let definitions = project.join(".newt/crews");
        std::fs::create_dir_all(&definitions).unwrap();
        std::fs::write(&config, "").unwrap();
        std::fs::write(definitions.join("restricted.toml"), "planner='local'").unwrap();
        if pinned {
            command.env("NEWT_CONFIG", &config);
        }
        command
            .current_dir(project)
            .arg("config")
            .assert()
            .failure()
            .stderr(
                predicate::str::contains("restricted.toml").and(predicate::str::contains("/flock")),
            );
    }
}

// Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 17:24 EST | Date: 2026-12-23
