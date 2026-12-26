//! #749 / #753. Exercise the actual confined member and read its receipt.

use super::*;
use newt_core::agentic::shepherd::MemberEnd;
use std::process::Stdio;

/// A plan can narrow the model call budget. A looser command-line setting
/// must not restore it, and an operator's tighter limit must still apply.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_spends_the_smaller_of_its_grant_and_the_run_allowance() {
    for (grant, configured, expected) in [(0, Some(3), 0), (3, Some(0), 0), (1, None, 1)] {
        let server = MockServer::start().await;
        let requests = Arc::new(Mutex::new(Vec::new()));
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(CaptureThenFinish {
                requests: requests.clone(),
            })
            .mount(&server)
            .await;
        let root = common::isolated_root();
        let workspace = root.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let instruction = root.path().join("instruction");
        let caveats = root.path().join("caveats.json");
        let trace = root.path().join("trace");
        std::fs::write(&instruction, "Finish without using a tool.").unwrap();
        let grant = newt_core::Caveats {
            max_calls: newt_core::CountBound::AtMost(grant),
            ..newt_core::Caveats::top()
        };
        std::fs::write(&caveats, serde_json::to_vec(&grant).unwrap()).unwrap();
        let mut command = tokio::process::Command::new(assert_cmd::cargo::cargo_bin("newt"));
        common::isolate(command.as_std_mut(), root.path());
        command
            .args(["--backend-endpoint", &server.uri()])
            .args([
                "--backend-model",
                NEMOTRON_MODEL,
                "--backend-kind",
                "openai",
            ])
            .args(["headless", "--confined", "--member", "--cwd"])
            .arg(&workspace)
            .arg("--instruction-file")
            .arg(&instruction)
            .arg("--member-caveats")
            .arg(&caveats)
            .arg("--events")
            .arg(&trace);
        if let Some(limit) = configured {
            command.arg("--run-allowance").arg(limit.to_string());
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let _lifeline = child.stdin.take().unwrap();
        let status = tokio::time::timeout(std::time::Duration::from_secs(30), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success(), "{status}");
        assert_eq!(requests.lock().unwrap().len(), expected, "{grant:?}");
        let end = MemberEnd::from_trace(&std::fs::read_to_string(&trace).unwrap()).unwrap();
        assert_eq!(end.model_calls, Some(expected as u32));
        assert_eq!(
            end.end == Some(newt_core::TurnEndReason::RunAllowance),
            expected == 0
        );
        assert_eq!(
            contract_from(&trace)["effective_config"]["run_allowance"],
            expected
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:04 EST | Date: 2026-12-25
