//! #1599. Apply the Linux filter in a child process and check the existing
//! socket refusals together with the anonymous pair used for internal IPC.
//! The child must use only raw syscalls and _exit after fork.
#![cfg(target_os = "linux")]

use newt_policy::netguard::egress_deny_program;
use serial_test::serial;

// Child exit codes (0 = the whole floor behaved correctly).
const OK: i32 = 0;
const INET_NOT_DENIED: i32 = 2; // seccomp did not stop a TCP socket → floor broken
const INET_WRONG_ERRNO: i32 = 3; // denied, but not our EACCES
const INET6_NOT_DENIED: i32 = 4;
const PACKET_NOT_DENIED: i32 = 5;
const UNIX_NOT_DENIED: i32 = 6;
const PAIR_DENIED: i32 = 7;
const APPLY_FAILED: i32 = 10;

#[test]
#[serial]
fn seccomp_denies_direct_and_local_sockets_but_preserves_internal_pairs() {
    // Build the BPF program in the parent (no allocation happens in the child).
    let prog = egress_deny_program().expect("egress-deny BPF program builds");

    // SAFETY: post-fork the child touches only raw syscalls and `_exit` — no
    // allocator, no mutex, nothing another thread could hold — so forking a
    // multi-threaded test binary here is safe.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");

    if pid == 0 {
        // ---- child ----
        if seccomp_apply(&prog).is_err() {
            unsafe { libc::_exit(APPLY_FAILED) };
        }
        // TCP over IPv4: normally allowed unprivileged → must now be denied.
        let s = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
        if s >= 0 {
            unsafe { libc::_exit(INET_NOT_DENIED) };
        }
        if errno() != libc::EACCES {
            unsafe { libc::_exit(INET_WRONG_ERRNO) };
        }
        // UDP over IPv6 (this is the DNS / datagram egress Landlock misses).
        let s6 = unsafe { libc::socket(libc::AF_INET6, libc::SOCK_DGRAM, 0) };
        if s6 >= 0 {
            unsafe { libc::_exit(INET6_NOT_DENIED) };
        }
        // Raw packet socket.
        let sp = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_RAW, 0) };
        if sp >= 0 {
            unsafe { libc::_exit(PACKET_NOT_DENIED) };
        }
        // No ambient local sockets. A fresh anonymous pair remains private.
        let su = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        if su >= 0 || errno() != libc::EACCES {
            unsafe { libc::_exit(UNIX_NOT_DENIED) };
        }
        for kind in [
            libc::SOCK_STREAM,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
        ] {
            let mut pair = [-1; 2];
            // SAFETY: writable space for both descriptors, closed at child exit.
            if unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, pair.as_mut_ptr()) } != 0 {
                unsafe { libc::_exit(PAIR_DENIED) };
            }
        }
        unsafe { libc::_exit(OK) };
    }

    // ---- parent ----
    let mut status: libc::c_int = 0;
    let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
    assert_eq!(waited, pid, "waitpid failed");
    assert!(libc::WIFEXITED(status), "child did not exit normally");
    let code = libc::WEXITSTATUS(status);
    assert_eq!(
        code, OK,
        "seccomp egress floor failed (child exit {code}): 2=TCP-not-denied, \
         3=wrong-errno, 4=UDPv6-not-denied, 5=raw-not-denied, 6=unix-not-denied, 7=pair-denied, \
         10=apply-failed"
    );
}

/// Apply the prebuilt filter in the child. Kept as a tiny wrapper so the child
/// body reads as raw syscalls.
fn seccomp_apply(prog: &seccompiler::BpfProgram) -> Result<(), String> {
    seccompiler::apply_filter(prog).map_err(|e| e.to_string())
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:08 EST | Date: 2026-12-25
