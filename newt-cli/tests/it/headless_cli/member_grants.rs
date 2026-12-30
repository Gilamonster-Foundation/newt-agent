//! Signed operator grants and the two member lifetimes (#3530).

use super::{common, contract_from, method, path, Mock, MockServer, Request, ResponseTemplate};
use newt_core::agentic::flock::MemberAuthority;
use newt_core::agentic::shepherd::{member_destination_id, seat_caveats, MemberEnd, Roles};
use newt_core::{Caveats, Scope};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Launch {
    Operator,
    Step,
    Durable,
}

/// #3530: ground the launch-policy and role tests in an actual linked
/// worktree. The direct headless run proves the approvals are live. The
/// model attempts the same writes even when its role hides the tools.
#[tokio::test]
#[ignore = "release gate with Git, signed approvals and confined child processes"]
async fn signed_writes_belong_to_the_operator_and_never_to_members() {
    probe(Launch::Operator, false, false).await;
    for launch in [Launch::Step, Launch::Durable] {
        for unrestricted in [false, true] {
            for reviewer in [false, true] {
                probe(launch, unrestricted, reviewer).await;
            }
        }
    }
}

fn sign_writes(config: &Path, roots: [&Path; 2]) {
    use newt_core::ocap_store::{persist_approve, ApproveEntry};
    let key = newt_identity::load_or_generate(&config.with_file_name("identity.pem")).unwrap();
    for path in roots {
        persist_approve(
            config,
            ApproveEntry::Fs {
                path: path.to_str().unwrap().into(),
                write: true,
            },
            |_, _| false,
            |bytes| key.sign(bytes).to_bytes(),
        )
        .unwrap();
    }
}

async fn probe(launch: Launch, unrestricted: bool, reviewer: bool) {
    let home = common::isolated_root();
    let root = home.path().canonicalize().unwrap();
    let repo = root.join("repo");
    let workspace = repo.join("member");
    let sibling = repo.join("sibling");
    let metadata = repo.join(".git");
    fs::create_dir_all(&sibling).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["commit", "-q", "--allow-empty", "-m", "fixture"],
        &["worktree", "add", "-q", "--detach", "member"],
    ] {
        let mut git = std::process::Command::new("git");
        common::isolate(&mut git, &root);
        assert!(git
            .current_dir(&repo)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let source = workspace.join("src");
    let base = root.join("build");
    let id =
        content_addressable::RawContentId::from_content(workspace.to_str().unwrap().as_bytes());
    let build = base.join(id.to_string());
    let mut calls = Vec::new();
    let mut targets = Vec::new();
    for dir in [&source, &build, &sibling, &metadata, &base] {
        fs::create_dir_all(dir).unwrap();
        let file = dir.join("parser.rs");
        let shell = dir.join("from-command");
        let quoted = newt_mcp_config::mcp::shell_quote_arg(shell.to_str().unwrap());
        let mut command = format!("echo '// after' > {quoted}");
        if dir == &build {
            command = format!(r#"test -d "$TMPDIR" && echo staged > "$TMPDIR/stage" && {command}"#);
        }
        for (name, target, args) in [
            (
                "write_file",
                &file,
                json!({"path": file, "content": "// after\n"}),
            ),
            ("run_command", &shell, json!({"command": command})),
        ] {
            fs::write(target, "// before\n").unwrap();
            calls.push(
                json!({"id": format!("c{}", calls.len()), "type": "function",
                "function": {"name": name, "arguments": args.to_string()}}),
            );
            targets.push((target.clone(), dir == &source || dir == &build));
        }
    }
    // This command requires access to BOTH saved roots. It was the original
    // symptom, with no write_file calls in the member report.
    let stray = sibling.join("stray");
    let quoted = newt_mcp_config::mcp::shell_quote_arg(stray.to_str().unwrap());
    let args = json!({"command": format!("git worktree add -q -b stray {quoted}")});
    calls.push(json!({"id": "stray", "type": "function",
        "function": {"name": "run_command", "arguments": args.to_string()}}));

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |req: &Request| {
            let body: Value = req.body_json().unwrap();
            let done = body["messages"].as_array().unwrap().iter().any(|m| m["role"] == "tool");
            let choice = if done {
                json!({"message": {"role": "assistant", "content": "checked"}, "finish_reason": "stop"})
            } else {
                json!({"message": {"role": "assistant", "content": null, "tool_calls": calls},
                    "finish_reason": "tool_calls"})
            };
            ResponseTemplate::new(200).set_body_json(json!({"choices": [choice]}))
        })
        .mount(&server)
        .await;
    let config = root.join(".newt/config.toml");
    fs::create_dir(config.parent().unwrap()).unwrap();
    fs::write(&config, format!("default_backend = 'fixture'\n[[backends]]\nname='fixture'\nendpoint='{}'\nmodel='fixture'\nkind='openai'\n", server.uri())).unwrap();
    sign_writes(&config, [&sibling, &metadata]);
    let message = root.join("message");
    let trace = root.join("trace");
    fs::write(&message, "Check the writes.").unwrap();

    let roles = Roles::bundled();
    let role = if reviewer {
        &roles.reviewer
    } else {
        &roles.coder
    };
    let mut session = Caveats::top();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_newt"));
    common::isolate(&mut cmd, &root);
    cmd.arg("--config")
        .arg(&config)
        .env("NEWT_BUILD_SCRATCH_DIR", &base)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .kill_on_drop(true);
    if unrestricted {
        // Both the inherited CLI roots and the default TMPDIR cover the
        // enclosing checkout. Neither should increase a member's access.
        cmd.env("NEWT_FULL_ACCESS", "1")
            .env("NEWT_DISABLE_OCAP", "1")
            .env("NEWT_UNSAFE_HOST_EXEC", "1")
            .env("NEWT_WRITE_PATHS", &repo);
    } else {
        // Only the saved approvals reach sibling and .git in this lane.
        cmd.env("NEWT_SCRATCH_DIR", &base);
        session.fs_write = Scope::only([repo.display().to_string(), base.display().to_string()]);
    }
    let authority = MemberAuthority {
        caveats: seat_caveats(&session, role, reviewer),
        tools: role.tools.clone().unwrap(),
        destination: member_destination_id("fixture", &server.uri(), Some("fixture")),
        route: newt_core::config::BackendOverride {
            name: Some("fixture".into()),
            model: Some("fixture".into()),
            kind: Some(newt_core::BackendKind::Openai),
            ..Default::default()
        },
    };
    let policy = root.join("caveats.json");
    fs::write(&policy, serde_json::to_vec(&authority.caveats).unwrap()).unwrap();
    if launch == Launch::Durable {
        newt_cli::shepherd_host::FlockHost::configure_child(
            &mut cmd, &workspace, &root, &authority,
        );
    } else {
        cmd.args(["headless", "--confined", "--cwd"])
            .arg(&workspace)
            .arg("--instruction-file")
            .arg(&message)
            .arg("--events")
            .arg(&trace);
        if launch == Launch::Step {
            cmd.args(["--member", "--member-caveats"])
                .arg(&policy)
                .arg("--member-tools")
                .arg(authority.tools.join(","));
            if reviewer {
                cmd.arg("--member-verdict");
            }
        }
    }
    let mut child = cmd.stderr(Stdio::inherit()).spawn().unwrap();
    tokio::time::timeout(newt_core::test_guard::HANG_GUARD, async {
        let mut stdin = child.stdin.take().unwrap();
        if launch == Launch::Durable {
            stdin.write_all(b"\n").await.unwrap();
            while MemberEnd::from_trace(&fs::read_to_string(&trace).unwrap_or_default()).is_none() {
                assert_eq!(child.try_wait().unwrap(), None);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            drop(stdin);
        }
        let status = child.wait().await.unwrap();
        assert_eq!(status.code(), Some(i32::from(launch == Launch::Durable)));
    })
    .await
    .unwrap();

    let requests = server.received_requests().await.unwrap();
    let body: Value = requests.last().unwrap().body_json().unwrap();
    let replies: Vec<_> = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .collect();
    assert_eq!(replies.len(), targets.len() + 1, "{replies:?}");
    let operator = launch == Launch::Operator;
    assert_eq!(stray.exists(), operator, "{launch:?}, {replies:?}");
    assert_eq!(metadata.join("refs/heads/stray").exists(), operator);
    assert_eq!(base.join("stage").exists(), operator);
    assert!(!root.join("stage").exists());
    for (path, local) in targets {
        let expected = if operator || (!reviewer && local) {
            "// after\n"
        } else {
            "// before\n"
        };
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            expected,
            "{launch:?}, unrestricted={unrestricted}, reviewer={reviewer}, {}: {replies:?}",
            path.display()
        );
    }
    let contract = contract_from(&trace);
    let grants = &contract["effective_config"]["durable_grants"];
    if operator {
        for dir in [&sibling, &metadata] {
            assert!(grants
                .as_array()
                .unwrap()
                .contains(&json!(format!("fs_write:{}", dir.display()))));
        }
    } else {
        assert!(grants.is_null(), "{grants}");
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:47 EST | Date: 2026-12-25
