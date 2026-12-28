//! #2955. A bound tool must be usable only under its exact declaration.
//! These checks are independent of whether this host can confine a child.

use super::*;
use crate::ExecOutcome;
use newt_policy::caveats::CountBound;
use serde_json::json;

const MANIFEST: &str = "---
name: length
description: Count items in a list.
parameters:
  type: object
  properties:
    items: {type: array, items: {type: integer}}
  required: [items]
caveats:
  exec: {only: [python3]}
  net: none
---
Count items.
";

fn python() -> Program {
    Program::Python("/usr/bin/python3".into())
}

fn source(document: &str, runner: &str) -> UserToolSource {
    UserToolSource {
        document: document.into(),
        entrypoint: "run.py".into(),
        runner: runner.into(),
    }
}

fn bind(workspace: &Path, manifest: &str, body: &str, grant: &Caveats) -> Result<Tool, String> {
    Tool::bind(source(manifest, body), python(), workspace, grant)
}

/// #2955. Captured launch targets still narrow a brief after discovery.
#[cfg(all(feature = "confine", target_os = "linux"))]
#[test]
fn an_operator_read_alias_keeps_its_launch_binding() {
    use std::{fs, os::unix::fs::symlink};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let file = root.join("data");
    let first = root.join("sample");
    fs::write(&first, "original").unwrap();
    symlink(&first, &file).unwrap();
    let grant = Caveats {
        fs_read: Scope::only([file.to_str().unwrap().to_owned()]),
        ..Caveats::top()
    };
    let bindings = crate::launch_authority::LaunchFsBindings::bind(&grant);
    fs::remove_file(&file).unwrap();
    fs::write(&file, "later file").unwrap();
    let spec = MANIFEST.replace("net: none", "fs_read: {only: [data]}");
    let fresh = bind(&root, &spec, "reader", &grant).unwrap();
    bindings.scope_sync(|| {
        assert!(bind(&root, &spec, "reader", &grant).is_err());
        assert!(!fresh.permitted(&grant, None));
    });
}

impl UserTools {
    /// Both kinds of dynamic name for wire tests. Missing arguments in the
    /// scripted calls keep the interpreter and reviewer out of these tests.
    pub(in crate::agentic) fn for_metrics_test(root: &Path) -> Self {
        let tool = bind(root, MANIFEST, "body", &Caveats::top()).unwrap();
        let mut catalog = Self::bundle(root, [tool]).unwrap();
        catalog.specialist = Some(python());
        catalog
    }
}

#[test]
fn schemas_and_source_ids_follow_the_same_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let grant = Caveats::top();
    let tool = bind(dir.path(), MANIFEST, "first", &grant).unwrap();
    let same = bind(dir.path(), MANIFEST, "first", &grant).unwrap();
    let changed = bind(dir.path(), MANIFEST, "next", &grant).unwrap();
    let renamed = bind(
        dir.path(),
        &MANIFEST.replace("length", "size"),
        "first",
        &grant,
    )
    .unwrap();
    assert_eq!(tool.id, same.id);
    assert_ne!(tool.id, changed.id);
    assert_ne!(tool.id, renamed.id);
    let loadout = UserTools::bundle(dir.path(), [tool]).unwrap();
    let (name, id, schema, authority) = loadout.entries().next().unwrap();
    assert_eq!(name, "user_length");
    assert_eq!(id, &same.id);
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(authority.fs_read, Scope::none());
    assert_eq!(authority.fs_write, Scope::none());
    assert_eq!(authority.net, Scope::none());
    assert!(same.validate(&json!({"items":[1,2]})));
    for bad in [
        json!(null),
        json!({}),
        json!({"items":[true]}),
        json!({"items":[],"other":0}),
    ] {
        assert!(!same.validate(&bad), "{bad}");
    }
}

#[test]
fn invalid_or_open_ended_declarations_never_enter_the_loadout() {
    let dir = tempfile::tempdir().unwrap();
    let grant = Caveats::top();
    for spec in [
        MANIFEST.replace("[items]", "[unknown]"),
        MANIFEST.replace("type: array", "type: missing"),
        MANIFEST.replace("type: integer", "$ref: elsewhere"),
        MANIFEST.replace("type: object", "type: object\n  additionalProperties: true"),
        MANIFEST.replace("[python3]", "[python3, sh]"),
        MANIFEST.replace("[python3]", "[sh]"),
        MANIFEST.replace("net: none", "net: {only: [example.org]}"),
        MANIFEST.replace("net: none", "fs_write: {only: ['.']}"),
        MANIFEST.replace("net: none", "fs_read: {only: ['..']}"),
    ] {
        assert!(bind(dir.path(), &spec, "body", &grant).is_err(), "{spec}");
    }
    let tools = ["one", "two"].map(|body| bind(dir.path(), MANIFEST, body, &grant).unwrap());
    assert!(UserTools::bundle(dir.path(), tools).is_err());
}

#[test]
fn a_file_grant_shapes_path_and_a_stale_call_loses_access() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let file = root.join("input.csv");
    std::fs::write(&file, "data").unwrap();
    let spec = MANIFEST
        .replace(
            "items: {type: array, items: {type: integer}}",
            "path: {type: string}",
        )
        .replace("[items]", "[path]")
        .replace("net: none", "fs_read: {only: [input.csv]}");
    let mut grant = Caveats {
        exec: Scope::only(["python3".to_owned()]),
        fs_read: Scope::only([file.to_str().unwrap().to_owned()]),
        ..Caveats::top()
    };
    let tool = bind(&root, &spec, "reader", &grant).unwrap();
    assert_eq!(
        tool.schema["properties"]["path"]["enum"],
        json!(["input.csv"])
    );
    assert!(tool.validate(&json!({"path":"input.csv"})));
    assert!(!tool.validate(&json!({"path":"other.csv"})));
    assert!(tool.permitted(&grant, None));
    assert!(!tool.permitted(&grant, Some(&Scope::none())));
    assert!(bind(&root, &spec.replace("input.csv", "."), "reader", &grant).is_err());
    #[cfg(all(feature = "confine", target_os = "linux"))]
    {
        std::fs::rename(&file, root.join("original.csv")).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(
            !tool.permitted(&grant, None),
            "a file must never become a directory grant"
        );
    }
    grant.fs_read = Scope::none();
    assert!(!tool.permitted(&grant, None));
    assert!(bind(&root, &spec, "reader", &grant).is_err());
    grant.exec = Scope::none();
    assert!(bind(&root, MANIFEST, "body", &grant).is_err());
    grant = Caveats {
        max_calls: CountBound::AtMost(1),
        ..Caveats::top()
    };
    assert!(bind(&root, MANIFEST, "body", &grant).is_err());
}

#[test]
fn directory_grants_bound_the_advertised_path_parameter() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("inputs")).unwrap();
    let spec = MANIFEST
        .replace(
            "items: {type: array, items: {type: integer}}",
            "path: {type: string}",
        )
        .replace("[items]", "[path]")
        .replace("net: none", "fs_read: {only: [inputs]}");
    let tool = bind(&root, &spec, "reader", &Caveats::top()).unwrap();
    for path in ["inputs", "inputs/a.txt", "inputs/.cache/a.txt"] {
        assert!(tool.validate(&json!({"path": path})), "{path}");
    }
    for path in [
        "other",
        "inputs/../other",
        "inputs/./name",
        "/inputs/t",
        "inputs//t",
    ] {
        assert!(!tool.validate(&json!({"path": path})), "{path}");
    }
    assert!(tool.schema["properties"]["path"]["pattern"].is_string());
}

#[test]
fn result_protocol_is_closed_and_content_remains_untrusted() {
    let success = br#"{"status":"success","content":[{"text":"hello"},{"text":"world"}]}"#;
    let (body, outcome) = protocol::decode("user_length", success);
    assert_eq!(outcome, ExecOutcome::Passed);
    assert_eq!(
        body,
        super::super::wrap_untrusted("user_length", "hello\nworld")
    );
    for bad in [
        "plain output",
        r#"["success",[{"text":"ok"}]]"#,
        r#"{"status":"success","content":[["positional"]]}"#,
        r#"{"status":{"success":null},"content":[{"text":"ok"}]}"#,
        "{\"status\":\"complete\",\"content\":[{\"text\":\"done\"}]}",
        "{\"status\":\"success\",\"content\":[]}",
        "{\"status\":\"success\",\"content\":[{\"text\":\"x\",\"extra\":true}]}",
        "{\"status\":\"success\",\"content\":[{\"text\":\"x\"}],\"extra\":true}",
        "{\"status\":\"error\",\"content\":[{\"text\":\"stopped\"}]}",
    ] {
        assert_eq!(
            protocol::decode("user_length", bad.as_bytes()).1,
            ExecOutcome::Failed
        );
    }
}

#[test]
fn operator_visibility_also_caps_promotion_and_member_inheritance() {
    use crate::agentic::tools::{select_exposed, ExposureSettings};
    let dir = tempfile::tempdir().unwrap();
    let tool = bind(dir.path(), MANIFEST, "body", &Caveats::top()).unwrap();
    let mut settings = ExposureSettings {
        user_tools: Some(Arc::new(UserTools::bundle(dir.path(), [tool]).unwrap())),
        ..Default::default()
    };
    let mut definitions = json!([]);
    settings.add_user_tools(&mut definitions);
    assert_eq!(definitions[0]["function"]["name"], "user_length");
    let (shown, policy) = select_exposed(
        definitions.clone(),
        &settings,
        None,
        &Default::default(),
        Default::default(),
    );
    assert_eq!(shown, definitions);
    assert!(policy.user_tools().is_some());
    assert!(settings.is_bound_user_tool("user_length"));
    assert!(!settings.is_bound_user_tool(SPAWN));
    settings.allow_list = Some(vec!["read_file".into()]);
    assert!(!settings.is_bound_user_tool("user_length"));
    let (shown, policy) = select_exposed(
        definitions.clone(),
        &settings,
        None,
        &Default::default(),
        Default::default(),
    );
    assert_eq!(shown, json!([]));
    assert!(policy.is_operator_hidden("user_length"));
    let found = crate::agentic::tool_search::execute_tool_search_for_disposition(
        "length",
        &definitions,
        crate::agentic::PromptDisposition::Act,
        Some(&policy),
    );
    assert!(!found.contains("user_length"), "{found}");
    assert!(policy
        .promote("user_length")
        .message("user_length")
        .is_some());
    assert!(settings
        .for_member(None, &Caveats::top())
        .user_tools
        .is_none());
}

/// #2955. A prepared operator catalog can outlive the original grants.
/// Re-evaluate the live read and execution ceilings and both call limits
/// before sending a request. The provider never invokes a tool.
#[tokio::test]
async fn reviewed_delegation_requires_live_authority_and_an_unbounded_parent() {
    use crate::{BackendKind, TurnDriver, TurnDriverConfig, TurnStatus};
    use wiremock::{matchers::path, Mock, MockServer, ResponseTemplate};
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().canonicalize().unwrap();
    for (read, exec, calls, run_limit, present) in [
        (true, true, CountBound::Unlimited, None, true),
        (false, true, CountBound::Unlimited, None, false),
        (true, false, CountBound::Unlimited, None, false),
        (true, true, CountBound::AtMost(1), None, false),
        (true, true, CountBound::Unlimited, Some(1), false),
    ] {
        let server = MockServer::start().await;
        Mock::given(path("/api/chat"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"message":{"content":"done"}})),
            )
            .mount(&server)
            .await;
        let mut config = TurnDriverConfig::new(
            server.uri(),
            "fixture",
            BackendKind::Ollama,
            workspace.to_str().unwrap(),
        );
        config.exposure.user_tools = Some(Arc::new(UserTools {
            workspace: workspace.clone(),
            tools: Default::default(),
            specialist: Some(python()),
        }));
        config.caveats = Caveats {
            fs_read: if read { Scope::All } else { Scope::none() },
            fs_write: Scope::none(),
            net: Scope::none(),
            exec: if exec {
                Scope::only(["python3".to_owned()])
            } else {
                Scope::none()
            },
            max_calls: calls,
            ..Caveats::top()
        };
        config.run_allowance = run_limit;
        let mut driver = TurnDriver::new(config);
        driver.submit("Finish now.").unwrap();
        assert!(matches!(driver.wait().await, TurnStatus::Completed(_)));
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let body = requests[0].body_json::<Value>().unwrap();
        let offered = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["function"]["name"] == SPAWN);
        assert_eq!(offered, present, "{read} {exec} {calls:?} {run_limit:?}");
    }
}

/// #2955. A reviewed worker gets a real, revocable brief. Two sources
/// with the same name and schema must produce different tool identities.
#[test]
fn a_reviewed_tool_keeps_its_own_grant_and_source_in_the_receipt() {
    use crate::agentic::tools::select_exposed;
    let root = tempfile::tempdir().unwrap();
    let mint = |body: &str, extra_read: bool| {
        let tool = bind(root.path(), MANIFEST, body, &Caveats::top()).unwrap();
        let mut grant = tool.grant.clone();
        if extra_read {
            grant.fs_read = Scope::only(["other.txt".to_owned()]);
        }
        let role = ["user_length".to_owned()];
        let mut exposure = ExposureSettings::default().for_member(Some(&role), &grant);
        exposure.user_tools = Some(Arc::new(UserTools::bundle(root.path(), [tool]).unwrap()));
        let job = exposure.start_brief(&grant, None).unwrap();
        let mut defs = json!([]);
        exposure.add_user_tools(&mut defs);
        let (wire, hidden) = select_exposed(
            defs,
            &exposure,
            None,
            &Default::default(),
            Default::default(),
        );
        assert_eq!(wire[0]["function"]["name"], "user_length");
        let receipt = job.0.receipt().unwrap();
        assert_eq!(receipt.tools.len(), 1);
        assert!(receipt.tools.contains_key("user_length"));
        assert!(!hidden.is_operator_hidden("user_length"));
        for name in [
            SPAWN,
            "tool_search",
            "read_file",
            "run_command",
            "user_other",
        ] {
            assert!(hidden.is_operator_hidden(name), "{name}");
        }
        drop(job);
        assert!(hidden.is_operator_hidden("user_length"));
        receipt
    };
    let first = mint("first", false);
    assert_eq!(first, mint("first", false));
    // A sibling tool's read root must not become part of this capability.
    assert_eq!(first, mint("first", true));
    let second = mint("second", false);
    assert_ne!(first.tools["user_length"], second.tools["user_length"]);
    assert_ne!(first.id, second.id);
}

/// #2955. Only an explicitly assigned search tool can discover a
/// reviewed definition. Removing the grant also removes pending promotion.
#[test]
fn reviewed_search_respects_narrowing_and_explicit_limits() {
    use crate::agentic::tools::select_exposed;
    let root = tempfile::tempdir().unwrap();
    let tool = bind(root.path(), MANIFEST, "source", &Caveats::top()).unwrap();
    let parent = tool.grant.clone();
    let catalog = Arc::new(UserTools::bundle(root.path(), [tool]).unwrap());
    let role = ["tool_search", "user_length"].map(String::from);
    for (exec, calls, permitted) in [
        (parent.exec.clone(), CountBound::Unlimited, true),
        (Scope::none(), CountBound::Unlimited, false),
        (parent.exec.clone(), CountBound::AtMost(2), false),
    ] {
        let mut exposure = ExposureSettings::default()
            .for_member(Some(&role), &parent)
            .with_member_discovery();
        exposure.user_tools = Some(catalog.clone());
        let grant = Caveats {
            exec,
            max_calls: calls,
            ..parent.clone()
        };
        let job = exposure.start_brief(&grant, None).unwrap();
        let mut defs = json!([{"type":"function","function":{"name":"tool_search"}}]);
        exposure.add_user_tools(&mut defs);
        let (mut wire, hidden) = select_exposed(
            defs.clone(),
            &exposure,
            None,
            &Default::default(),
            Default::default(),
        );
        let find = || {
            crate::agentic::tool_search::execute_tool_search_for_disposition(
                "length",
                &defs,
                crate::agentic::PromptDisposition::Act,
                Some(&hidden),
            )
            .contains("user_length")
        };
        assert_eq!(find(), permitted);
        assert_eq!(hidden.is_hidden("user_length"), permitted);
        let _ = hidden.promote("user_length");
        job.0.retain(&role[..1]);
        hidden.append_promoted(&mut wire);
        assert!(!find());
        assert!(hidden.is_operator_hidden("user_length"));
        assert_eq!(wire.as_array().unwrap().len(), 1);
        assert!(!job.0.receipt().unwrap().tools.contains_key("user_length"));
    }
}

#[cfg(all(feature = "confine", target_os = "linux"))]
mod confined;
mod parameters;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 13:48 EST | Date: 2026-12-27
