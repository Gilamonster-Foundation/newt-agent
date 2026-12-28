//! #2955. After the trusted interpreter starts, a user tool needs memory,
//! reading its delegated files and writing its piped response. It needs no
//! more exec, process creation, networking or local sockets.

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn build() -> Result<seccompiler::BpfProgram, String> {
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule, TargetArch,
    };
    use std::collections::BTreeMap;
    let mut calls = BTreeMap::new();
    for number in [
        libc::SYS_read,
        libc::SYS_pread64,
        libc::SYS_write,
        libc::SYS_close,
        libc::SYS_fstat,
        libc::SYS_newfstatat,
        libc::SYS_lseek,
        libc::SYS_getdents64,
        libc::SYS_getcwd,
        libc::SYS_readlinkat,
        libc::SYS_brk,
        libc::SYS_mmap,
        libc::SYS_munmap,
        libc::SYS_mprotect,
        libc::SYS_mremap,
        libc::SYS_madvise,
        libc::SYS_futex,
        libc::SYS_getrandom,
        libc::SYS_clock_gettime,
        libc::SYS_getpid,
        libc::SYS_gettid,
        libc::SYS_rt_sigaction,
        libc::SYS_rt_sigprocmask,
        libc::SYS_rt_sigreturn,
        libc::SYS_exit,
        libc::SYS_exit_group,
    ] {
        calls.insert(number, Vec::new());
    }
    // Landlock authorizes the pathname. The syscall gate permits only read
    // opens, even on hosts where truncation is a separate right.
    let mask = (libc::O_ACCMODE | libc::O_CREAT | libc::O_TRUNC | libc::O_APPEND) as u64;
    let read = SeccompCondition::new(2, SeccompCmpArgLen::Dword, SeccompCmpOp::MaskedEq(mask), 0)
        .map_err(|e| e.to_string())?;
    calls.insert(
        libc::SYS_openat,
        vec![SeccompRule::new(vec![read]).map_err(|e| e.to_string())?],
    );
    let filter = SeccompFilter::new(
        calls,
        SeccompAction::Errno(libc::EPERM as u32),
        SeccompAction::Allow,
        TargetArch::try_from(std::env::consts::ARCH).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    BpfProgram::try_from(filter).map_err(|e| e.to_string())
}

/// Host-fixed seccomp program for the isolated Python bootstrap, using
/// the same compiler as the network guard. No tool inputs enter this argv.
#[must_use]
pub fn python_floor() -> Option<String> {
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    {
        let program = build().ok()?;
        if program.is_empty() {
            return None;
        }
        let rows = program
            .into_iter()
            .map(|i| (i.code, i.jt, i.jf, i.k))
            .collect::<Vec<_>>();
        serde_json::to_string(&rows).ok()
    }
    #[cfg(not(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )))]
    None
}

/// Private entry point of the CLI carrying the sh interpreter.
pub const SHELL_HELPER: &str = "__user-tool-sh";

/// Install the same no-child, no-socket floor in an already confined
/// single-threaded host helper before it accepts user bytes.
///
/// # Errors
/// Refuse to interpret a script if any required restriction fails.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub fn install() -> Result<(), String> {
    let program = build()?;
    for (axis, cap) in [
        (libc::RLIMIT_CPU, 5),
        (libc::RLIMIT_CORE, 0),
        (libc::RLIMIT_AS, 512 * 1024 * 1024),
        (libc::RLIMIT_NOFILE, 64),
    ] {
        let mut limits = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: both calls receive valid pointers to local rlimit values.
        if unsafe { libc::getrlimit(axis, &mut limits) } != 0 {
            return Err("could not inspect child limits".into());
        }
        limits.rlim_max = limits.rlim_max.min(cap);
        limits.rlim_cur = limits.rlim_cur.min(limits.rlim_max);
        // SAFETY: the limits were read for this axis and only lowered.
        if unsafe { libc::setrlimit(axis, &limits) } != 0 {
            return Err("could not set child limits".into());
        }
    }
    seccompiler::apply_filter_all_threads(&program)
        .map_err(|_| "could not install the tool policy".into())
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:42 EST | Date: 2026-12-26
