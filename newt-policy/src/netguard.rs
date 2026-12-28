//! Linux deny-all network guard for confined children (#1599).
//!
//! The guard closes inherited descriptors and denies socket creation,
//! including local sockets. It keeps only anonymous Unix stream and
//! sequenced-packet pairs for communication inside the confined job.
//!
//! Private builds inherit their own pre-exec network policy. It can retain
//! private loopback on successful setup. No ordinary guard is sufficient
//! evidence for the separate credential-bearing broker.

/// Whether the seccomp egress-deny floor can be built and installed on this
/// platform. Linux-only; elsewhere the confined executor fails closed before a
/// child would run, so there is nothing to filter.
#[must_use]
pub fn egress_deny_supported() -> bool {
    cfg!(target_os = "linux")
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeMap;

    use seccompiler::{
        apply_filter, BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition,
        SeccompFilter, SeccompRule, TargetArch,
    };

    /// The only internal IPC socket pairs we retain are anonymous Unix
    /// streams and sequenced packets. Preserve the usual descriptor flags.
    fn pair_denials() -> Result<Vec<SeccompRule>, String> {
        let differs = |index, value: i32| {
            SeccompCondition::new(
                index,
                SeccompCmpArgLen::Dword,
                SeccompCmpOp::Ne,
                value as u64,
            )
            .map_err(|e| e.to_string())
        };
        let rule = |conditions| SeccompRule::new(conditions).map_err(|e| e.to_string());
        // Conditions in a rule are ANDed. A type outside every supported
        // combination is denied, as is any other domain or protocol.
        let mut outside_allowed_types = Vec::new();
        for kind in [libc::SOCK_STREAM, libc::SOCK_SEQPACKET] {
            for flags in [
                0,
                libc::SOCK_CLOEXEC,
                libc::SOCK_NONBLOCK,
                libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            ] {
                outside_allowed_types.push(differs(1, kind | flags)?);
            }
        }
        Ok(vec![
            rule(vec![differs(0, libc::AF_UNIX)?])?,
            rule(vec![differs(2, 0)?])?,
            rule(outside_allowed_types)?,
        ])
    }

    /// Build the filter for a denied-network child before installation.
    pub fn egress_deny_program() -> Result<BpfProgram, String> {
        let per_syscall = BTreeMap::from([
            (libc::SYS_socket, Vec::new()),
            (libc::SYS_socketpair, pair_denials()?),
            (libc::SYS_io_uring_setup, Vec::new()),
        ]);
        let filter = SeccompFilter::new(
            per_syscall,
            SeccompAction::Allow,
            SeccompAction::Errno(libc::EACCES as u32),
            TargetArch::try_from(std::env::consts::ARCH).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;

        BpfProgram::try_from(filter).map_err(|e| e.to_string())
    }

    /// Close every inherited file descriptor `>= 3` so a confined child cannot
    /// use a descriptor the parent left open. An already-open fd is a capability
    /// that BYPASSES pathname confinement (Landlock governs `open`, not an
    /// inherited fd), so an unintended inherited fd would let a hostile child read
    /// or write an out-of-fence object. stdio (0/1/2 — the confined pipes) is
    /// preserved. Call child-side just before exec.
    pub fn close_inherited_fds() {
        // `close_range(3, ~0, 0)` closes the whole upper range in one syscall
        // (Linux 5.9+). Raw syscall rather than the libc wrapper: the libc crate
        // only exposes `close_range()` for glibc, and the musl (Alpine) build
        // needs this too. SAFETY: no memory effects; closing an already-closed
        // fd is harmless.
        let rc = unsafe { libc::syscall(libc::SYS_close_range, 3, libc::c_uint::MAX, 0) };
        if rc == 0 {
            return;
        }
        // Fallback for a pre-5.9 kernel (ENOSYS): enumerate /proc/self/fd, collect
        // first (so the dir handle is dropped before we close), then close each.
        if let Ok(entries) = std::fs::read_dir("/proc/self/fd") {
            let fds: Vec<i32> = entries
                .flatten()
                .filter_map(|e| e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()))
                .filter(|&fd| fd >= 3)
                .collect();
            for fd in fds {
                // SAFETY: closing a possibly-stale fd returns EBADF, ignored.
                unsafe { libc::close(fd) };
            }
        }
    }

    /// Install the egress-deny filter on the CURRENT thread; it is inherited
    /// across `execve` and by every descendant. Irreversible — call immediately
    /// before handing off to the confined program. `apply_filter` sets
    /// `PR_SET_NO_NEW_PRIVS` first, so no privilege is required.
    pub fn install_egress_deny() -> Result<(), String> {
        let prog = egress_deny_program()?;
        apply_filter(&prog).map_err(|e| e.to_string())
    }

    /// Distinct exit/return codes the egress probe reports, so a caller (the
    /// `newt-net-guard --probe-egress` self-test, an executor probe) can tell
    /// exactly which family the kernel failed to deny.
    pub mod probe_code {
        pub const OK: i32 = 0;
        pub const TCP_NOT_DENIED: i32 = 2;
        pub const TCP_WRONG_ERRNO: i32 = 3;
        pub const UDP_NOT_DENIED: i32 = 4;
        pub const RAW_NOT_DENIED: i32 = 5;
        pub const UNIX_NOT_DENIED: i32 = 6;
    }

    /// Check the installed direct and local socket restrictions on this
    /// thread. The guard reports the first failure to its caller.
    ///
    /// # Safety
    /// Calls `libc::socket`/`close`; must run after `install_egress_deny`.
    pub fn probe_egress_denied() -> Result<(), i32> {
        // TCP over IPv4: normally openable unprivileged, so its denial proves
        // seccomp is doing the work.
        let s = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
        if s >= 0 {
            unsafe { libc::close(s) };
            return Err(probe_code::TCP_NOT_DENIED);
        }
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if errno != libc::EACCES {
            return Err(probe_code::TCP_WRONG_ERRNO);
        }
        // UDP over IPv6 — the DNS / datagram egress Landlock misses.
        let s6 = unsafe { libc::socket(libc::AF_INET6, libc::SOCK_DGRAM, 0) };
        if s6 >= 0 {
            unsafe { libc::close(s6) };
            return Err(probe_code::UDP_NOT_DENIED);
        }
        // Raw packet socket.
        let sp = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_RAW, 0) };
        if sp >= 0 {
            unsafe { libc::close(sp) };
            return Err(probe_code::RAW_NOT_DENIED);
        }
        let su = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        if su >= 0 {
            unsafe { libc::close(su) };
            return Err(probe_code::UNIX_NOT_DENIED);
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EACCES) {
            return Err(probe_code::UNIX_NOT_DENIED);
        }
        Ok(())
    }

    /// The full child-side guard sequence — cgroup join, fd hygiene, seccomp
    /// egress deny — then `exec`. This is the body shared by BOTH the standalone
    /// `newt-net-guard` helper bin AND the `newt __net-guard` self-exec path
    /// (`current_exe`), so a released `newt` carries everything the confined
    /// executor needs without shipping a second binary.
    ///
    /// `args` is everything AFTER the guard selector:
    /// `[--cgroup-procs PATH]? (--probe-egress | -- PROGRAM [ARGS...])`.
    /// Never returns: it `exec`s the program or `exit`s with a diagnostic code.
    /// Fail-closed: if the seccomp floor cannot be installed it exits `120`
    /// rather than exec the program unconfined.
    pub fn run_guard_and_exec<I>(args: I) -> !
    where
        I: IntoIterator<Item = std::ffi::OsString>,
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let mut args = args.into_iter().peekable();

        // Optional leading `--cgroup-procs PATH`: join the cgroup-v2 subtree the
        // executor created, BEFORE anything forks, so every descendant (incl. a
        // setsid / double-fork daemon) is a member and the executor's
        // `cgroup.kill` reaches the whole tree. Best-effort: a failure leaves the
        // killpg fallback in place.
        if args.peek().is_some_and(|a| a == "--cgroup-procs") {
            args.next();
            if let Some(path) = args.next() {
                let pid = std::process::id().to_string();
                if let Err(e) = std::fs::write(&path, &pid) {
                    eprintln!("newt-net-guard: cgroup join failed (killpg fallback applies): {e}");
                }
            }
        }

        // Close any parent-left descriptor (>= 3): an inherited fd bypasses
        // pathname confinement, so drop it before the program can observe it.
        close_inherited_fds();

        // Build spawns already installed their network floor atomically with
        // Landlock in the child: either a private loopback namespace or the
        // deny-all filters. Reinstalling the full socket denial here would
        // destroy loopback in the successful namespace. This internal selector
        // is supplied only by the build spawn path, never from model argv/env.
        let inherited_build = args.peek().is_some_and(|a| a == "--inherit-build-network");
        if inherited_build {
            args.next();
        } else if let Err(e) = install_egress_deny() {
            eprintln!("newt-net-guard: seccomp install failed (fail-closed): {e}");
            std::process::exit(120);
        }

        let first = args.next();

        // Self-test: prove the floor is active on this process, exit with its code.
        if first.as_deref().is_some_and(|s| s == "--probe-egress") {
            match probe_egress_denied() {
                Ok(()) => std::process::exit(0),
                Err(code) => std::process::exit(code),
            }
        }

        // Exec mode: `... -- PROGRAM ARGS...`
        if first.as_deref().map(|s| s != "--").unwrap_or(true) {
            eprintln!(
                "newt-net-guard: usage: [--cgroup-procs PATH] (--probe-egress | -- PROGRAM ARGS...)"
            );
            std::process::exit(2);
        }
        let Some(prog) = args.next() else {
            eprintln!("newt-net-guard: no program after --");
            std::process::exit(2);
        };

        let c_prog = CString::new(prog.as_bytes()).expect("program path has no interior NUL");
        let mut c_args: Vec<CString> = vec![c_prog.clone()];
        for a in args {
            c_args.push(CString::new(a.as_bytes()).expect("arg has no interior NUL"));
        }
        let mut ptrs: Vec<*const libc::c_char> = c_args.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());

        // SAFETY: `c_prog`/`ptrs` are valid, NUL-terminated, and outlive the
        // call; `execvp` only returns on error.
        unsafe {
            libc::execvp(c_prog.as_ptr(), ptrs.as_ptr());
        }
        let e = std::io::Error::last_os_error();
        eprintln!("newt-net-guard: exec {prog:?} failed: {e}");
        std::process::exit(122);
    }
}

#[cfg(target_os = "linux")]
pub use linux::{
    close_inherited_fds, egress_deny_program, install_egress_deny, probe_code, probe_egress_denied,
    run_guard_and_exec,
};

/// The child-side guard is a Linux-only mechanism; the confined executor fails
/// closed on other platforms before a child would run, so this path is
/// unreachable in production. Refuse loudly if invoked anyway.
#[cfg(not(target_os = "linux"))]
pub fn run_guard_and_exec<I: IntoIterator<Item = std::ffi::OsString>>(_args: I) -> ! {
    eprintln!("newt __net-guard: unsupported platform — fail closed");
    std::process::exit(121);
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn egress_deny_program_builds_a_nonempty_bpf_filter() {
        // Mocked tier: the BPF program compiles for this arch and is non-empty
        // (an empty program would make `apply_filter` refuse). The real-resource
        // `netguard_egress_deny` test grounds that the kernel HONORS it.
        let prog = egress_deny_program().expect("egress-deny BPF builds");
        assert!(
            !prog.is_empty(),
            "an empty BPF program would be rejected by apply_filter"
        );
    }

    #[test]
    fn egress_deny_supported_on_linux() {
        assert!(egress_deny_supported());
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:08 EST | Date: 2026-12-25
