//! #3831. Exercise each boundary with both accepted and refused inputs.

use crate::agentic::tools::validate_tool_call;
use crate::git_hardening::checked_git_read;
use crate::git_staging::validate_branch_name;
use crate::Scope;
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;
use serde_json::{json, Value};

fn both<S: Strategy>(strategy: S, accept: impl Fn(S::Value) -> bool) {
    let mut runner = TestRunner::deterministic();
    let mut outcomes = [false; 2];
    for _ in 0..64 {
        let item = strategy.new_tree(&mut runner).unwrap().current();
        outcomes[usize::from(accept(item))] = true;
    }
    assert_eq!(outcomes, [true; 2]);
}

fn arguments() -> impl Strategy<Value = (Value, Option<Value>)> {
    (any::<String>(), 0..6u8).prop_map(|(value, form)| {
        let object = json!({"content":value});
        match form {
            0 => (object.clone(), Some(object)),
            1 => (Value::String(object.to_string()), Some(object)),
            2 => (Value::String(format!("{object}!")), None),
            3 => (Value::String(json!([value]).to_string()), None),
            4 => (json!([value]), None),
            _ => (Value::Null, Some(json!({}))),
        }
    })
}

fn branches() -> impl Strategy<Value = (String, bool)> {
    ("[a-z]{1,15}", "[a-z0-9]{1,18}", 0..5u8).prop_map(|(team, name, form)| {
        let branch = match form {
            0 => format!("{team}/{name}"),
            1 => format!("{team}//{name}"),
            2 => format!("{team}/{name}.lock"),
            3 => format!("{team}/.{name}"),
            _ => format!("{team}/{name} "),
        };
        (branch, form == 0)
    })
}

fn git_paths() -> impl Strategy<Value = (String, bool)> {
    ("[a-z]{1,16}", any::<bool>())
}

fn allowed_git_path(name: &str, inside: bool) -> bool {
    let temp = tempfile::tempdir().unwrap();
    let refs = temp.path().canonicalize().unwrap().join(".git/refs");
    let heads = refs.join("heads");
    let tags = refs.join("tags");
    for dir in [&heads, &tags] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(format!("fixture-{name}")), "").unwrap();
    }
    let dir = if inside {
        heads.clone()
    } else {
        heads.join("../tags")
    };
    let grant = Scope::only([heads.to_str().unwrap().to_owned()]);
    checked_git_read(&dir.join(format!("fixture-{name}")), &grant).is_ok()
}

proptest! {
    #[test]
    fn tool_arguments_keep_only_the_expected_object((raw, expected) in arguments()) {
        let actual = validate_tool_call(Some("write_file"), &raw).ok().map(|(_, args)| args);
        prop_assert_eq!(actual, expected);
    }

    #[test]
    fn git_branch_components_obey_the_ref_grammar((name, accepted) in branches()) {
        prop_assert_eq!(validate_branch_name(&name).is_ok(), accepted);
    }

    #[test]
    fn git_inputs_obey_the_resolved_path_grant((name, inside) in git_paths()) {
        prop_assert_eq!(allowed_git_path(&name, inside), inside);
    }
}

#[test]
fn tool_arguments_reach_acceptance_and_refusal() {
    both(arguments(), |(args, _)| {
        validate_tool_call(Some("write_file"), &args).is_ok()
    });
}

#[test]
fn branch_names_reach_acceptance_and_refusal() {
    both(branches(), |(name, _)| validate_branch_name(&name).is_ok());
}

#[test]
fn git_paths_reach_acceptance_and_refusal() {
    both(git_paths(), |(name, inside)| {
        allowed_git_path(&name, inside)
    });
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:48 EST | Date: 2026-12-25
