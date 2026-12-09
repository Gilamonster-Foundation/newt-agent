use super::*;

/// Tries a write, a TCP connect and a datagram sent on an AF_INET6 socket:
/// Linux refuses the socket itself, Seatbelt on macOS the send. Only a
/// `PermissionError` (EACCES or EPERM) counts as denied: a refused connect
/// or any other errno is reported as itself, so an unconfined run cannot
/// pass for a confined one. `TARGET` is a fresh path in a directory the
/// test owns, so a fence that fails to deny the write touches nothing else.
#[cfg(all(any(target_os = "linux", target_os = "macos"), feature = "confine"))]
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
    attempt("socket", lambda: socket.socket(socket.AF_INET6, socket.SOCK_DGRAM).sendto(b"x", ("::1", 9))),
]), flush=True)
"#;

/// The script is untrusted code: confined, it cannot write a file, reach the
/// network, or send on a network socket. Spawns a real confined python3, so this
/// grounds the confinement the script runner relies on.
#[cfg(all(any(target_os = "linux", target_os = "macos"), feature = "confine"))]
#[tokio::test]
async fn the_script_cannot_write_connect_or_send() {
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
#[cfg(all(any(target_os = "linux", target_os = "macos"), feature = "confine"))]
#[test]
fn no_python3_on_the_path_is_refused_with_the_reason() {
    let empty = std::ffi::OsStr::new("/nonexistent-newt-path");
    let refused = Child::interpreter(Some(empty)).unwrap_err();
    assert!(refused.contains("needs python3 on PATH"), "{refused}");
}

/// The script runs on Linux and macOS: elsewhere the switch refuses with
/// the reason.
#[test]
fn the_script_runner_refuses_off_linux_and_macos_with_the_reason() {
    for os in ["windows", "freebsd"] {
        let refused = unsupported_on(os).unwrap();
        assert!(
            refused.contains("runs on Linux and macOS only") && refused.contains(os),
            "{refused}"
        );
    }
    assert_eq!(unsupported_on("linux"), None);
    assert_eq!(unsupported_on("macos"), None);
}

/// #3545: on macOS the Xcode shim is never what runs. The `python3` in the
/// selected developer tool directory replaces it; with none, the switch
/// refuses with the reason. Any other python3, or any OS but macOS, is kept.
#[cfg(all(any(target_os = "linux", target_os = "macos"), feature = "confine"))]
#[test]
fn the_xcode_shim_is_replaced_by_the_real_interpreter_or_refused() {
    let tools = tempfile::tempdir().unwrap();
    let real = tools.path().join("python3");
    std::fs::write(&real, "").unwrap();
    let real = std::fs::canonicalize(real).unwrap();
    let shim = std::path::PathBuf::from(XCODE_SHIM);

    let picked = unshimmed(shim.clone(), "macos", || Some(tools.path().into()));
    assert_eq!(picked, Ok(real.clone()));
    let empty = tempfile::tempdir().unwrap();
    for dir in [None, Some(empty.path().to_path_buf())] {
        let refused = unshimmed(shim.clone(), "macos", || dir.clone()).unwrap_err();
        assert!(
            refused.contains("python3 is the Xcode shim; install a python3"),
            "{dir:?}: {refused}"
        );
    }
    let never = || -> Option<std::path::PathBuf> {
        panic!("the tool directory is asked only for the shim")
    };
    assert_eq!(unshimmed(shim.clone(), "linux", never), Ok(shim));
    assert_eq!(unshimmed(real.clone(), "macos", never), Ok(real));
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
