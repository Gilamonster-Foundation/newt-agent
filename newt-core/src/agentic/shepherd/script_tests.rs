use super::*;

/// Tries a write, a TCP connect and an AF_INET6 socket. Only a
/// `PermissionError` (EACCES or EPERM) counts as denied: a refused connect
/// or any other errno is reported as itself, so an unconfined run cannot
/// pass for a confined one. `TARGET` is a fresh path in a directory the
/// test owns, so a fence that fails to deny the write touches nothing else.
#[cfg(all(target_os = "linux", feature = "confine"))]
const PROBE: &str = r#"
import json, socket
def attempt(name, act):
    try:
        act()
        return name + ": allowed"
    except PermissionError:
        return name + ": denied"
    except OSError as error:
        return f"{name}: not denied ({type(error).__name__}, errno {error.errno})"
print(json.dumps([
    attempt("write", lambda: open(TARGET, "x").write("x")),
    attempt("connect", lambda: socket.create_connection(("127.0.0.1", 9), timeout=2)),
    attempt("socket", lambda: socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)),
]), flush=True)
"#;

/// The script is untrusted code: confined, it cannot write a file, reach the
/// network, or open a network socket. Spawns a real confined python3, so this
/// grounds the confinement the script runner relies on.
#[cfg(all(target_os = "linux", feature = "confine"))]
#[tokio::test]
async fn the_script_cannot_write_connect_or_open_a_socket() {
    let owned = tempfile::tempdir().unwrap();
    let target = owned.path().join("probe-write");
    let source = format!("TARGET = {:?}\n{PROBE}", target.to_str().unwrap());
    let mut child = Child::spawn(&source).expect("the probe starts confined");
    let line = child.line().await.unwrap_or_default();
    let stderr = child.stderr().await;
    let results: Vec<String> = serde_json::from_str(&line)
        .unwrap_or_else(|_| panic!("probe printed {line:?}; stderr: {stderr}"));
    assert_eq!(
        results,
        ["write: denied", "connect: denied", "socket: denied"],
        "stderr: {stderr}"
    );
    assert!(!target.exists());
}

/// With no python3 on the `PATH` it is given, the switch refuses with the
/// reason instead of running anything.
#[cfg(all(target_os = "linux", feature = "confine"))]
#[test]
fn no_python3_on_the_path_is_refused_with_the_reason() {
    let empty = std::ffi::OsStr::new("/nonexistent-newt-path");
    let refused = Child::interpreter(Some(empty)).unwrap_err();
    assert!(refused.contains("needs python3 on PATH"), "{refused}");
}

/// 1b runs the script on Linux only: elsewhere the switch refuses with the
/// reason, as it does on Windows.
#[test]
fn the_script_runner_refuses_off_linux_with_the_reason() {
    for os in ["macos", "windows", "freebsd"] {
        let refused = unsupported_on(os).unwrap();
        assert!(
            refused.contains("runs on Linux only") && refused.contains(os),
            "{refused}"
        );
    }
    assert_eq!(unsupported_on("linux"), None);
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
