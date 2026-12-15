//! #3680: the same failure reached by a different command is named as a
//! repeat. Live: `git rebase main` stopped on a conflict, the model aborted and
//! ran `git rebase upstream/main`, which stopped on the same conflict. The
//! exact-arguments guard saw two different calls.
//!
//! Real git through the real shell, because "the same failure" is what the
//! repository looks like after the command: this grounds the fingerprint's
//! unit tests in `repeat_call_guard_tests`, which use fixed ids.
use super::*;
use crate::agentic::tools::disable_ocap_tests::{env_lock, EnvVar};

/// Setup runs through the shared hermetic fixture git, so no ambient config
/// leaks in. The repository's own identity serves the git the loop runs.
fn git(dir: &std::path::Path, args: &[&str]) {
    let home = tempfile::TempDir::new().unwrap();
    let out = crate::agentic::tools::git_fixture::hermetic_git(dir, home.path())
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// `topic` changes `f` one way, `main` another; `upstream` is a different
/// commit with `main`'s tree, so rebasing onto either stops on the same hunk.
fn conflicted_repo() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    let d = dir.path();
    git(d, &["init", "-q", "-b", "main"]);
    git(d, &["config", "user.name", "t"]);
    git(d, &["config", "user.email", "t@example.invalid"]);
    std::fs::write(d.join("f"), "base\n").unwrap();
    git(d, &["add", "f"]);
    git(d, &["commit", "-qm", "base"]);
    git(d, &["checkout", "-qb", "topic"]);
    std::fs::write(d.join("f"), "topic\n").unwrap();
    git(d, &["commit", "-qam", "topic change"]);
    git(d, &["checkout", "-q", "main"]);
    std::fs::write(d.join("f"), "main\n").unwrap();
    git(d, &["commit", "-qam", "main change"]);
    git(d, &["checkout", "-qb", "upstream"]);
    git(d, &["commit", "-q", "--allow-empty", "-m", "sync"]);
    git(d, &["checkout", "-q", "topic"]);
    dir
}

/// [`run_commands_as`] with full access, as the live session ran.
async fn run_commands(commands: &[&str]) -> Vec<String> {
    run_commands_as(commands, true).await
}

/// Drive the OpenAI loop through `commands`, one `run_command` per round, and
/// return the tool result each command produced, in order. Confined, the
/// native broker refuses `git rebase` before it runs.
async fn run_commands_as(commands: &[&str], full_access: bool) -> Vec<String> {
    let _settings = default_loop_settings();
    let _lock = env_lock().await;
    let _ocap = if full_access {
        EnvVar::set("NEWT_DISABLE_OCAP", "1")
    } else {
        EnvVar::unset("NEWT_DISABLE_OCAP")
    };
    let repo = conflicted_repo();
    let workspace = repo.path().to_string_lossy().into_owned();
    let server = MockServer::start().await;
    let round = Arc::new(AtomicUsize::new(0));
    let script: Vec<serde_json::Value> = commands
        .iter()
        .enumerate()
        .map(|(i, command)| {
            serde_json::json!({"role": "assistant", "content": "", "tool_calls": [{
                "id": format!("call_{i}"), "type": "function", "function": {
                    "name": "run_command",
                    "arguments": serde_json::json!({"command": command}).to_string()}}]})
        })
        .chain([serde_json::json!({"role": "assistant", "content": "done"})])
        .collect();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ScriptedOpenAi {
            round: round.clone(),
            script,
        })
        .mount(&server)
        .await;
    let messages = msgs();
    let caveats = Caveats::top();
    let uri = server.uri();
    let mut c = ctx(&uri, &messages, &caveats);
    c.kind = BackendKind::Openai;
    c.workspace = &workspace;
    chat_complete(c, &mut NoMcp).await.expect("dispatch");
    let last = server.received_requests().await.unwrap();
    let body = body_json(last.last().unwrap());
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap_or_default().to_string())
        .collect()
}

const NAMED: &str = "same failure as `git rebase main`";

#[tokio::test]
#[serial_test::serial(anthropic_loop_env)]
async fn a_rebase_onto_another_ref_that_stops_on_the_same_conflict_is_named() {
    let results = run_commands(&[
        "git rebase main",
        "git rebase --abort",
        "git rebase upstream",
    ])
    .await;
    assert_eq!(results.len(), 3, "{results:#?}");
    assert!(results[0].contains("CONFLICT"), "{results:#?}");
    assert!(!results[0].contains(NAMED), "{results:#?}");
    assert!(results[2].contains(NAMED), "{results:#?}");
}

#[tokio::test]
#[serial_test::serial(anthropic_loop_env)]
async fn a_real_change_to_the_conflicted_file_between_failures_is_not_named() {
    let results = run_commands(&[
        "git rebase main",
        "git rebase --abort",
        "printf 'topic, reworked\\n' > f && git commit -qam rework",
        "git rebase upstream",
    ])
    .await;
    eprintln!("RESULTS {results:#?}");
    assert_eq!(results.len(), 4, "{results:#?}");
    assert!(results[3].contains("CONFLICT"), "{results:#?}");
    assert!(!results[3].contains("same failure as"), "{results:#?}");
}

/// #3686 review: a refusal is a policy answer, not a fault to fix. Confined,
/// the broker refuses both rebases in the same words, and two different
/// commands that run and are denied a read print the same output and change no
/// files. Neither pair gets a note.
#[tokio::test]
#[serial_test::serial(anthropic_loop_env)]
async fn a_refused_command_reached_twice_by_different_commands_is_not_named() {
    use std::os::unix::fs::PermissionsExt;
    // Outside the workspace, so the tree observer never has to read it.
    let outside = tempfile::TempDir::new().unwrap();
    let locked = outside.path().join("locked");
    std::fs::write(&locked, "secret\n").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let locked = locked.display();
    let (read_a, read_b) = (
        format!("cat {locked} && true"),
        format!("true && cat {locked}"),
    );
    let results = run_commands_as(
        &["git rebase main", "git rebase upstream", &read_a, &read_b],
        false,
    )
    .await;
    assert_eq!(results.len(), 4, "{results:#?}");
    assert!(results[1].contains("No command ran"), "{results:#?}");
    assert_eq!(
        results[2],
        results[3].split("\nrepeat:").next().unwrap(),
        "{results:#?}"
    );
    for result in &results {
        assert!(!result.contains("same failure as"), "{results:#?}");
    }
}
