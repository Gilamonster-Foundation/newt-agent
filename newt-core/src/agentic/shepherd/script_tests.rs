use super::*;

/// The script is untrusted code: confined, it cannot write a file, reach the
/// network, or open a network socket. Spawns a real confined python3, so this
/// grounds the confinement the script runner relies on.
#[cfg(all(unix, feature = "confine"))]
#[tokio::test]
async fn the_script_cannot_write_connect_or_open_a_socket() {
    let probe = r#"
import json, socket, sys
def attempt(name, act):
    try:
        act()
        return name + ": allowed"
    except OSError as error:
        return name + ": denied"
results = [
    attempt("write", lambda: open("/tmp/newt-script-probe", "w").write("x")),
    attempt("connect", lambda: socket.create_connection(("127.0.0.1", 9), timeout=2)),
    attempt("socket", lambda: socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)),
]
print(json.dumps(results), flush=True)
"#;
    let mut child = Child::spawn(probe).expect("the probe starts confined");
    let line = child.line().await.unwrap_or_default();
    let stderr = child.stderr().await;
    let results: Vec<String> = serde_json::from_str(&line)
        .unwrap_or_else(|_| panic!("probe printed {line:?}; stderr: {stderr}"));
    assert_eq!(
        results,
        ["write: denied", "connect: denied", "socket: denied"],
        "stderr: {stderr}"
    );
}

#[test]
fn only_script_rust_or_nothing_names_a_runner() {
    assert_eq!(runner_named(""), Ok(false));
    assert_eq!(runner_named("rust"), Ok(false));
    assert_eq!(runner_named("script"), Ok(true));
    assert!(runner_named("scirpt")
        .unwrap_err()
        .contains("not a shepherd runner"));
}
