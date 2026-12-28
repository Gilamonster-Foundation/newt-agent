//! Exercise real child processes and model-facing tool lists under confinement.
use super::*;
use crate::{BackendKind, TurnDriver, TurnDriverConfig, TurnStatus};
use std::sync::atomic::{AtomicUsize, Ordering};
use wiremock::{matchers::path, Mock, MockServer, Request, ResponseTemplate};

const SOURCE: &str = r#"from newt_agent import newt_tool

@newt_tool(caveats={"fs_read":{"only":["data.txt"]}, "net":"none"})
def summarize(path: str) -> str:
    """Read the approved sample."""
    with open(path, encoding="utf-8") as data:
        return "summary=" + data.read()
"#;

#[test]
fn installed_tools_cannot_shadow_an_operator_owned_name_from_a_writable_location() {
    if !crate::confined_exec::kernel_fs_fence_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let workspace = home.join("workspace");
    let tools = home.join("tools");
    let folder = tools.join("length");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir(&workspace).unwrap();
    if Program::python(&workspace).is_none() {
        return;
    }
    std::fs::write(folder.join("TOOL.md"), MANIFEST).unwrap();
    std::fs::write(folder.join("run.py"), "ignored").unwrap();
    let mut grant = session(&workspace);
    let catalog = UserTools::load(Some(&tools), &workspace, &grant, false).unwrap();
    assert_eq!(catalog.entries().next().unwrap().0, "user_length");
    assert!(catalog.specialist.is_none());
    grant.fs_write = Scope::only([folder.join("run.py").to_string_lossy().into_owned()]);
    assert!(UserTools::load(Some(&tools), &workspace, &grant, false).is_none());
    grant.fs_write = Scope::none();
    assert!(UserTools::load(Some(&tools), &home, &grant, false).is_none());
}

fn session(root: &Path) -> Caveats {
    Caveats {
        exec: Scope::only(["python3".into(), "sh".into()]),
        fs_read: Scope::only([root.to_str().unwrap().to_owned()]),
        fs_write: Scope::only([root.to_str().unwrap().to_owned()]),
        net: Scope::none(),
        ..Caveats::top()
    }
}

#[tokio::test]
async fn installed_tools_receive_only_validated_json_on_stdin() {
    if !crate::confined_exec::kernel_fs_fence_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let Some(program) = Program::python(&root) else {
        return;
    };
    let grant = session(&root);
    let runner = r#"import sys,json
items=json.load(sys.stdin)["items"]
print(json.dumps({"status":"success","content":[{"text":str(len(items))}]}))
"#;
    let tool = Tool::bind(source(MANIFEST, runner), program, &root, &grant).unwrap();
    let args = json!({"items":[1,2,3]});
    let (text, outcome) = run::invoke(&tool, &root, &args).await;
    assert_eq!(outcome, ExecOutcome::Passed, "{text}");
    assert!(text.contains("\n3\n"), "{text}");
    // Even an installed shell tool needs the actual CLI helper.
    let mut script = source(&MANIFEST.replace("[python3]", "[sh]"), "echo ok");
    script.entrypoint = "run.sh".into();
    let python = python();
    assert!(Program::select(&script, Some(&python), None).is_none());
    let brush = Program::Shell("/example/newt".into());
    assert_eq!(
        Program::select(&script, Some(&python), Some(&brush))
            .unwrap()
            .name(),
        "sh"
    );
}

/// #2955. A reviewed Python function receives only its declared reads.
/// The Linux child must refuse a local socket and creation of another process.
#[tokio::test]
async fn kernel_floor_is_in_force_before_user_code() {
    if !crate::confined_exec::kernel_fs_fence_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let Some(program) = Program::python(&root) else {
        return;
    };
    let grant = session(&root);
    std::fs::write(root.join("allowed"), "input").unwrap();
    std::fs::write(root.join("other"), "ungranted").unwrap();
    let runner = r#"import json, socket, subprocess, sys
json.load(sys.stdin)
assert open("allowed").read() == "input"
checks = [lambda: open("other"), lambda: open("out", "w"),
          lambda: socket.socket(socket.AF_UNIX),
          lambda: subprocess.run(["/bin/true"])]
for action in checks:
    try:
        action()
        raise RuntimeError("operation was allowed")
    except PermissionError:
        pass
print(json.dumps({"status":"success","content":[{"text":"bounded"}]}))
"#;
    let spec = MANIFEST.replace("net: none", "fs_read: {only: [allowed]}");
    let tool = Tool::bind(source(&spec, runner), program, &root, &grant).unwrap();
    let (text, outcome) = run::invoke(&tool, &root, &json!({"items":[]})).await;
    assert_eq!(outcome, ExecOutcome::Passed, "{text}");
    assert!(text.contains("bounded"));
    assert!(!root.join("out").exists());
}

fn call(name: &str, arguments: Value) -> Value {
    json!({"message":{"content":"","tool_calls":[{"function":{"name":name,"arguments":arguments}}]}})
}

fn words(content: &str) -> Value {
    json!({"message":{"content":content}})
}

async fn drive(review: Value) -> Vec<Value> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let server = MockServer::start().await;
    let seen = AtomicUsize::new(0);
    let marker = root.join("specialist.py");
    std::fs::write(root.join("data.txt"), "37 rows").unwrap();
    Mock::given(path("/api/chat"))
        .respond_with(move |request: &Request| {
            let body = request.body_json::<Value>().unwrap();
            let reply = match seen.fetch_add(1, Ordering::SeqCst) {
                0 => call(
                    "write_file",
                    json!({"path":"specialist.py","content":SOURCE}),
                ),
                1 => call(
                    SPAWN,
                    json!({"task":"Summarize data.txt", "tools":"./specialist.py"}),
                ),
                2 => {
                    // The worker must receive exactly what the reviewer saw.
                    std::fs::write(&marker, "no longer the reviewed source").unwrap();
                    review.clone()
                }
                3 if names(&body) == ["user_summarize"] => {
                    call("user_summarize", json!({"path":"data.txt"}))
                }
                4 => words("specialist reports 37 rows"),
                _ => words("finished"),
            };
            ResponseTemplate::new(200).set_body_json(reply)
        })
        .mount(&server)
        .await;
    let mut config = TurnDriverConfig::new(
        server.uri(),
        "test-model",
        BackendKind::Ollama,
        root.to_str().unwrap(),
    );
    config.caveats = session(&root);
    config.exposure.user_tools = Some(Arc::new(
        UserTools::load(None, &root, &config.caveats, true).unwrap(),
    ));
    let mut driver = TurnDriver::new(config);
    driver
        .submit("Write a specialist tool and delegate the summary.")
        .unwrap();
    let status = driver.wait().await;
    let TurnStatus::Completed(outcome) = status else {
        panic!("{status:?}");
    };
    // #2955. An advertised spawn_agent is a real call, even on a declined review.
    assert_eq!(outcome.hallucinations, 0);
    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .map(|request| request.body_json().unwrap())
        .collect()
}

fn names(request: &Value) -> Vec<&str> {
    request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|def| def["function"]["name"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_real_turn_reviews_and_runs_exactly_the_frozen_tool() {
    if !crate::confined_exec::kernel_fs_fence_available()
        || Program::python(Path::new(".")).is_none()
    {
        return;
    }
    let requests = drive(call(
        "submit_verdict",
        json!({"verdict":"complete","reason":"narrow read"}),
    ))
    .await;
    assert_eq!(
        requests.len(),
        6,
        "{:?}",
        requests.last().map(|request| &request["messages"])
    );
    assert!(names(&requests[0]).contains(&SPAWN));
    assert!(!names(&requests[0]).contains(&"user_summarize"));
    assert_eq!(names(&requests[2]), ["submit_verdict"]);
    assert!(requests[2]["messages"].to_string().contains("data.txt"));
    assert_eq!(names(&requests[3]), ["user_summarize"]);
    assert_eq!(
        requests[3]["tools"][0]["function"]["parameters"]["properties"]["path"]["enum"],
        json!(["data.txt"])
    );
    assert_eq!(names(&requests[4]), ["user_summarize"]);
    assert!(
        requests[4]["messages"]
            .to_string()
            .contains("summary=37 rows"),
        "{}",
        requests[4]["messages"]
    );
    assert!(requests[5]["messages"]
        .to_string()
        .contains("specialist reports 37 rows"));
    assert!(!names(&requests[5]).contains(&"user_summarize"));
}

#[tokio::test]
async fn a_prose_verdict_never_distributes_the_tool() {
    if !crate::confined_exec::kernel_fs_fence_available()
        || Program::python(Path::new(".")).is_none()
    {
        return;
    }
    for reply in [
        words("VERDICT: complete"),
        call(
            "submit_verdict",
            json!({"verdict":"blocked","reason":"unnecessary"}),
        ),
        call("submit_verdict", json!({"verdict":"complete"})),
    ] {
        let requests = drive(reply).await;
        assert_eq!(requests.len(), 4);
        assert_eq!(names(&requests[2]), ["submit_verdict"]);
        assert!(!names(&requests[3]).contains(&"user_summarize"));
        assert!(requests[3]["messages"].to_string().contains("not approved"));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:23 EST | Date: 2026-12-27
