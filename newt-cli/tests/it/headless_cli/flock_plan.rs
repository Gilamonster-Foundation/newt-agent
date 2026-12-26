//! The plan command must run shepherd even without the old opt-in.
use super::*;
use std::path::Path;

fn baseline(home: &Path, repo: &Path) {
    std::fs::create_dir(repo).unwrap();
    std::fs::write(repo.join("base.txt"), "complete\n").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "base.txt"],
        &["commit", "-qm", "baseline"],
    ] {
        let mut git = std::process::Command::new("git");
        common::isolate(&mut git, home);
        assert!(git.current_dir(repo).args(args).status().unwrap().success());
    }
}

/// Grounds #3584 and #800 through the CLI, real Git worktrees and a loopback
/// model. Both checks already pass, so neither step should have to land an edit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_plan_execution_accepts_two_unchanged_steps() {
    let peer = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(CaptureThenFinish {
            requests: Arc::default(),
        })
        .mount(&peer)
        .await;
    let root = common::isolated_root();
    let home = root.path();
    let repo = home.join("repo");
    baseline(home, &repo);
    let config = home.join(".newt");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("config.toml"), format!(
        "default_backend = 'fixture'\n[[backends]]\nname = 'fixture'\nendpoint = '{}'\nmodel = 'fixture'\nkind = 'openai'\napi = 'chat_completions'\n[tui]\nshepherd_attempts = 1\n",
        peer.uri()
    )).unwrap();

    let file = repo.join("steps.toml");
    let log = repo.join("steps.run.toml");
    let source = r#"[[subtask]]
id = "first"
instruction = "Check the existing baseline"
verify = "test -f base.txt"
[subtask.caveat_policy]
fs_read = "all"
fs_write = "all"

[[subtask]]
id = "second"
instruction = "Confirm the same baseline"
deps = ["first"]
verify = "test -f base.txt"
[subtask.caveat_policy]
fs_read = "all"
fs_write = "all"
"#;
    std::fs::write(&file, source).unwrap();
    let command = || {
        let mut cmd = common::newt_at(home);
        cmd.current_dir(&repo)
            .env("NEWT_FLOCK_NORMALIZE", "none")
            .args(["plan", "steps.toml"])
            .timeout(std::time::Duration::from_secs(60));
        cmd
    };
    command().arg("--shepherd").assert().success();
    assert!(!log.exists());
    assert!(peer.received_requests().await.unwrap().is_empty());

    for args in [
        &["--execute"][..],
        &["--one-shot", "--locked-verify", "test -f base.txt"],
    ] {
        // A one-shot file cannot approve its own checks.
        let input = if args[0] == "--one-shot" {
            source.replace("test -f base.txt", "false")
        } else {
            source.to_string()
        };
        std::fs::write(&file, &input).unwrap();
        command()
            .args(args)
            .assert()
            .success()
            .stdout(predicates::str::contains("✓ plan complete"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), input);
        let logged =
            newt_core::plan::Plan::from_toml_str(&std::fs::read_to_string(&log).unwrap()).unwrap();
        assert!(logged.is_complete());
        assert_eq!(logged.leaves().len(), 2);
        assert!(logged
            .leaves()
            .iter()
            .all(|s| s.artifact_ref.is_none() && s.verify.as_deref() == Some("test -f base.txt")));
        std::fs::remove_file(&log).unwrap();
    }
    assert!(peer.received_requests().await.unwrap().len() >= 4);
}

/// #757. Even preview can diagnose a team grant no leaf needs. Finish before
/// authoring, backend setup, creating a worktree or opening a run log.
#[test]
fn preview_explains_a_team_ceiling_that_no_step_needs() {
    let root = common::isolated_root();
    let home = root.path();
    let file = home.join("broad.toml");
    std::fs::write(
        &file,
        r#"
[team_ceiling]
net = "all"
[[subtask]]
id = "check"
needs = "read_only"
instruction = "Inspect the provided text"
"#,
    )
    .unwrap();
    for execute in [false, true] {
        let mut cmd = common::newt_at(home);
        cmd.args(["plan", "broad.toml"]);
        if execute {
            cmd.arg("--execute");
        }
        cmd.assert().failure().stderr(predicates::str::contains(
            "team_ceiling exceeds the leaf requests on net",
        ));
        assert!(!home.join("broad.run.toml").exists());
    }
}

/// #2955. A reviewed file assignment reaches a real worker in a linked
/// worktree. Only the named parser is offered for editing, while the host
/// runs the acceptance command and the reviewer receives a read-only seat.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn assigned_parser_carries_from_plan_to_member_and_review() {
    use serde_json::{json, Value};
    use std::fs;
    let root = common::isolated_root();
    let home = root.path();
    let repo = home.join("repo");
    baseline(home, &repo);
    let git = |args: &[&str]| {
        let mut cmd = std::process::Command::new("git");
        common::isolate(&mut cmd, home);
        let result = cmd.current_dir(&repo).args(args).output().unwrap();
        assert!(
            result.status.success(),
            "{:?}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    fs::create_dir(repo.join("src")).unwrap();
    fs::create_dir(repo.join("tests")).unwrap();
    let original = "pub fn parse(s: &str) -> &str { s }\n";
    let fixed = "pub fn parse(s: &str) -> &str { s.trim() }\n";
    let protected = "assert_eq!(parse(\" 42 \"), \"42\");\n";
    fs::write(repo.join("src/parser.rs"), original).unwrap();
    fs::write(repo.join("tests/parser.rs"), protected).unwrap();
    git(&["add", "src", "tests"]);
    git(&["commit", "-qm", "parser fixture"]);
    let peer = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |req: &Request| {
            let body: Value = req.body_json().unwrap();
            let reviewer = body["tools"].as_array().is_some_and(|tools| {
                tools
                    .iter()
                    .any(|t| t["function"]["name"] == "submit_verdict")
            });
            let done = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["role"] == "tool");
            let (name, args) = if reviewer {
                (
                    "submit_verdict",
                    json!({"verdict":"complete","reason":"The parser trims whitespace."}),
                )
            } else {
                (
                    "write_file",
                    json!({"path":"src/parser.rs","content":fixed}),
                )
            };
            let mut message = json!({"role":"assistant","content":"done"});
            let reason = if done {
                "stop"
            } else {
                message["content"] = Value::Null;
                message["tool_calls"] = json!([{"index":0,"id":"c1","type":"function",
                    "function":{"name":name,"arguments":args.to_string()}}]);
                "tool_calls"
            };
            if body["stream"] == true {
                let frame = json!({"choices":[{"index":0,"delta":message,"finish_reason":reason}]});
                return ResponseTemplate::new(200).set_body_raw(
                    format!("data: {frame}\n\ndata: [DONE]\n\n").into_bytes(),
                    "text/event-stream",
                );
            }
            ResponseTemplate::new(200)
                .set_body_json(json!({"choices":[{"message":message,"finish_reason":reason}]}))
        })
        .mount(&peer)
        .await;
    let config = home.join(".newt/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(config,format!("default_backend = 'fixture'\n[[backends]]\nname = 'fixture'\nendpoint = '{}'\nmodel = 'fixture'\nkind = 'openai'\napi = 'chat_completions'\n[tui]\nshepherd_attempts = 1\n",peer.uri())).unwrap();
    fs::write(
        repo.join("steps.toml"),
        r#"[[subtask]]
id = "repair"
instruction = "Trim whitespace when parsing"
context = ["src/parser.rs"]
verify = "grep -q trim src/parser.rs"
[subtask.caveat_policy]
fs_read = "all"
fs_write = "all"
"#,
    )
    .unwrap();
    let mut cmd = common::newt_at(home);
    let output = cmd
        .current_dir(&repo)
        .env("NEWT_FLOCK_NORMALIZE", "none")
        .args(["plan", "steps.toml", "--execute"])
        .timeout(newt_core::test_guard::HANG_GUARD)
        .output()
        .unwrap();
    let bodies: Vec<Value> = peer
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| r.body_json().unwrap())
        .collect();
    let writer = bodies.iter().find_map(|b| {
        b["tools"]
            .as_array()?
            .iter()
            .find(|t| t["function"]["name"] == "write_file")
    });
    assert!(writer.is_some(), "no writer, {output:?}");
    assert_eq!(
        writer.unwrap()["function"]["parameters"]["properties"]["path"]["enum"],
        json!(["src/parser.rs"])
    );
    assert!(output.status.success(), "{output:?}");
    let review = bodies
        .iter()
        .find_map(|b| {
            let tools = b["tools"].as_array()?;
            tools
                .iter()
                .any(|t| t["function"]["name"] == "submit_verdict")
                .then_some(tools)
        })
        .expect("reviewer examined the accepted change");
    assert!(!review.iter().any(|t| t["function"]["name"] == "write_file"));
    let logged = newt_core::plan::Plan::from_toml_str(
        &fs::read_to_string(repo.join("steps.run.toml")).unwrap(),
    )
    .unwrap();
    let commit = logged.subtasks[0]
        .artifact_ref
        .as_ref()
        .unwrap()
        .commit
        .as_deref()
        .unwrap();
    assert_eq!(git(&["show", &format!("{commit}:src/parser.rs")]), fixed);
    assert_eq!(
        git(&["show", &format!("{commit}:tests/parser.rs")]),
        protected
    );
    assert_eq!(
        fs::read_to_string(repo.join("src/parser.rs")).unwrap(),
        original
    );
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:56 EST | Date: 2026-12-25
