//! #3832: the offer, discovery, request report and execution must all use
//! the same finite set. A model can send a stale call despite the schema.

use super::*;
use crate::agentic::request_report::RequestReport;
use crate::agentic::shepherd::MemberWrites;
use serde_json::json;

fn files(paths: &[&str]) -> MemberWrites {
    MemberWrites::new(paths.iter().copied().map(String::from)).unwrap()
}

fn write_path(tools: &Value) -> &Value {
    let tool = tools
        .as_array()
        .unwrap()
        .iter()
        .find(|def| def["function"]["name"] == "write_file")
        .expect("writer");
    &tool["function"]["parameters"]["properties"]["path"]["enum"]
}

/// #3834. The generic file tools accept absolute names. A scoped writer
/// instead requires the literal spelling selected by the operator.
#[test]
fn the_scoped_writer_explains_the_exact_relative_path() {
    let scope = ExposureSettings::default().with_member_writes(files(&["src/parser.rs"]));
    let (defs, policy) = derive_with(&scope);
    let writer = defs
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["function"]["name"] == "write_file")
        .unwrap();
    let field = &writer["function"]["parameters"]["properties"]["path"];
    assert_eq!(field["enum"], json!(["src/parser.rs"]));
    let advice = field["description"].as_str().expect("path instructions");
    assert!(advice.contains("relative") && advice.contains("exact"));
    let allowed = |path: &str| {
        policy.permits_write_arguments(
            "write_file",
            &json!({"path":path,"content":"fn parse() {}"}),
        )
    };
    assert!(allowed("src/parser.rs"));
    assert!(!allowed("/workspace/src/parser.rs"));
    assert!(!allowed("./src/parser.rs"));
}

#[test]
fn offer_and_execution_agree_including_stale_calls() {
    let settings = ExposureSettings::default().with_member_writes(files(&[
        "src/util.rs",
        "src/parser.rs",
        "src/parser.rs",
    ]));
    let (first, old) = derive_with(&settings);
    let call = |path: &str| json!({"path": path, "content": ""});
    assert_eq!(write_path(&first), &json!(["src/parser.rs", "src/util.rs"]));
    assert!(old.permits_write_arguments("write_file", &call("src/util.rs")));
    let narrower = settings.with_member_writes(files(&["src/parser.rs", "tests/parser.rs"]));
    let (second, policy) = derive_with(&narrower);
    assert_eq!(write_path(&second), &json!(["src/parser.rs"]));
    assert!(policy.permits_write_arguments("write_file", &call("src/parser.rs")));
    for path in [
        "src/util.rs",
        "src/parser.rs/other",
        "../src/parser.rs",
        "tests/parser.rs",
    ] {
        assert!(
            !policy.permits_write_arguments("write_file", &call(path)),
            "{path}"
        );
    }
    for extra in ["move_from", "copy_from", "command"] {
        let mut args = call("src/parser.rs");
        args[extra] = json!({"path":"tests/parser.rs"});
        assert!(!policy.permits_write_arguments("write_file", &args));
    }
    assert!(!policy.permits_write_arguments("write_file", &json!({"path":"src/parser.rs"})));
    for name in [
        "edit_file",
        "delete_file",
        "run_command",
        "web_fetch",
        "git",
    ] {
        assert!(policy.is_operator_hidden(name), "{name}");
        assert!(!names(&second).contains(&name.to_string()));
    }
    let report = |tools: &Value| RequestReport::build(&[], Some(tools.as_array().unwrap()), &[]);
    let id = report(&second).tool_set_id().unwrap();
    assert_ne!(report(&first).tool_set_id(), Some(id));
    let (repeat, _) =
        derive_with(&ExposureSettings::default().with_member_writes(files(&["src/parser.rs"])));
    assert_eq!(report(&repeat).tool_set_id(), Some(id));
    assert!(report(&second).to_markdown().contains(&id.to_string()));
    assert!(RequestReport::build(&[], None, &[]).tool_set_id().is_none());
    let (disjoint, _) = derive_with(&narrower.with_member_writes(files(&["src/util.rs"])));
    assert!(!names(&disjoint).contains(&"write_file".to_owned()));
    let (fresh, _) =
        derive_with(&ExposureSettings::default().with_member_writes(files(&["src/util.rs"])));
    assert_eq!(write_path(&fresh), &json!(["src/util.rs"]));
}

#[test]
fn a_finite_request_never_broadens_a_read_only_role_or_file_grant() {
    let grant = files(&["src/parser.rs"]);
    let mut denied = Caveats {
        fs_write: Scope::none(),
        ..Caveats::top()
    };
    let root = std::path::Path::new("work");
    assert!(grant.restrict(root, &mut denied).is_err());
    assert_eq!(denied.fs_write, Scope::none());
    let reviewer = ExposureSettings::default()
        .for_member(None, &denied)
        .with_member_writes(grant.clone());
    let (_, policy) = derive_with(&reviewer);
    assert!(policy.is_operator_hidden("write_file"));
    let mut allowed = Caveats::top();
    grant.restrict(root, &mut allowed).unwrap();
    assert_eq!(
        allowed.fs_write,
        Scope::only([root.join("src/parser.rs").to_str().unwrap().to_string()])
    );
    assert_eq!(allowed.exec, Scope::none());
    assert_eq!(allowed.net, Scope::none());
    let before = allowed.clone();
    assert!(files(&["src/parser.rs", "tests/parser.rs"])
        .restrict(root, &mut allowed)
        .is_err());
    assert_eq!(allowed, before);
    for invalid in [
        "",
        "/root",
        "..",
        "a/../b",
        ".git/config",
        "x/.GIT/config",
        ".newt/settings",
        "src//out",
        "src/.",
        "C:/file",
        "src\\file",
        "src/line\nnext",
    ] {
        assert!(
            MemberWrites::new([invalid.to_owned()]).is_err(),
            "{invalid:?}"
        );
    }
    assert!(MemberWrites::new([]).is_err());
}

/// A fresh search starts from the unspecialized catalog. Its description and
/// schema must be taken from the same set as the original model request.
#[test]
fn a_search_uses_the_briefs_exact_catalog() {
    let settings = ExposureSettings::default().with_member_writes(files(&["src/parser.rs"]));
    let (first, hidden) = derive_with(&settings);
    let mut catalog = derive_with(&ExposureSettings::default()).0;
    assert_ne!(write_path(&catalog), write_path(&first));
    hidden.scope_search(&mut catalog);
    assert_eq!(write_path(&catalog), write_path(&first));
    let search = crate::agentic::tool_search::execute_tool_search_for_disposition(
        "edit_file",
        &catalog,
        PromptDisposition::Act,
        Some(&hidden),
    );
    assert!(!search.lines().any(|line| line.starts_with("- edit_file ")));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 13:43 EST | Date: 2026-12-27
