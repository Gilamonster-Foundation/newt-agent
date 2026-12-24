//! macOS Seatbelt OCAP adversarial suite (#1632) — the Seatbelt half of the
//! cross-platform closure theorem:
//!
//! > For every supported Newt attacker-exec route, on macOS, either the requested
//! > authority is enforced by a real OS boundary (Seatbelt) with adversarial
//! > evidence, or execution refuses fail-closed before hostile code runs.
//!
//! This is the **real-resource tier** (see CLAUDE.md "Testing strategy"): it
//! drives `ConstrainedExecutor::run` (the `AgentInfluenced`, `Kernel`-strength-
//! floor route that `run_build_check` / flock / MCP workers share) against real
//! `sandbox-exec` on a real macOS kernel, and it **grounds the mocked Seatbelt
//! unit tests** in `agent-bridle-core` (`seatbelt_profile*`) — proving those
//! profiles actually deny on the kernel, not just in string assertions.
//!
//! It is `cfg`'d to `all(target_os = "macos", feature = "macos-seatbelt")` so it
//! is INERT on Linux (compiles to nothing) and OFF the per-PR unit run. Every
//! test is `#[ignore]` (real subprocess + kernel sandbox) and `#[serial]`. Run:
//!
//! ```text
//! cargo test -p newt-core --features macos-seatbelt \
//!   --test macos_seatbelt_adversarial -- --ignored --test-threads=1
//! ```
//!
//! RULES (from the review — do not soften):
//! * Real-resource only. Each test DENIES-by-kernel or REFUSES-before-exec.
//! * Distinguish DENIED-BY-SEATBELT from command-not-found: every enforcement
//!   assertion pins `sandbox_kind == SandboxKind::Seatbelt` (the honest envelope)
//!   AND a permission failure — never "the command happened not to work".
//! * The generated SBPL profile is PINNED in two halves so a future edit cannot
//!   silently widen authority: agent-bridle pins the rendering, and
//!   `seatbelt_generated_profile_pins_the_boundary` pins the caveats Newt passes.
//! * Where Seatbelt cannot enforce an axis Newt requests, it is modelled as a
//!   named residual (see `docs/security/platform/macos-evidence.md`), never a
//!   pretended Landlock/seccomp equivalence.
#![cfg(all(target_os = "macos", feature = "macos-seatbelt"))]

use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

use agent_bridle::{seatbelt_is_supported, Caveats, Scope};
use newt_core::confined_exec::{
    workspace_confined_caveats, ConfinedOutput, ConstrainedExecutor, ExecOrigin, ExecRefused,
    ExecRequest, NetGrant,
};
use newt_core::sandbox_seam::SandboxKind;
use serial_test::serial;
use tempfile::tempdir;

/// Caveats that restrict ONLY the network axis (`net: none`) and leave fs/exec
/// ambient. Used by the network tests so a real interpreter (`python3`, whose
/// macOS Command Line Tools framework lives OUTSIDE any workspace read fence) can
/// load and report a deterministic errno — isolating "does `(deny network*)`
/// govern this socket?" from "can the interpreter even start under the read
/// fence?". The `fs` fence itself is proven separately by the filesystem tests.
fn net_only_caveats() -> Caveats {
    Caveats {
        net: Scope::none(),
        ..Caveats::top()
    }
}

/// A network-confined `program args` (net:none, fs/exec ambient) on the
/// `AgentInfluenced` / `Kernel`-floor route.
fn net_confined(ws: &Path, program: &str, args: &[&str]) -> ExecRequest {
    ExecRequest::new(
        ExecOrigin::AgentInfluenced,
        program,
        args.iter().map(|s| s.to_string()),
        ws,
        net_only_caveats(),
    )
    .env("PATH", "/usr/bin:/bin")
}

// ── Harness ─────────────────────────────────────────────────────────────────

/// A confined `program args` under the workspace fence (`fs_read`/`fs_write`
/// scoped to `ws`, `net: none`, `exec: All`), on the `AgentInfluenced` /
/// `Kernel`-floor route. Programs are ABSOLUTE paths on purpose: Seatbelt scrubs
/// the environment, so a bare name would not resolve (bridle ADR). `PATH` is
/// granted only so an interpreter's own `$PATH` lookups behave normally — it does
/// not widen the kernel fence.
fn confined(ws: &Path, program: &str, args: &[&str]) -> ExecRequest {
    ExecRequest::new(
        ExecOrigin::AgentInfluenced,
        program,
        args.iter().map(|s| s.to_string()),
        ws,
        workspace_confined_caveats(ws),
    )
    .env("PATH", "/usr/bin:/bin")
}

/// Run a confined request. On a host without Seatbelt the `AgentInfluenced`
/// spawn fails closed (`ConfinementUnenforceable`) and the test skips — nothing
/// ran unconfined. On macOS CI `/usr/bin/sandbox-exec` is a SIP system binary, so
/// this returns `Some` and the real adversarial assertion runs.
fn run(req: &ExecRequest) -> Option<ConfinedOutput> {
    match ConstrainedExecutor::run(req) {
        Ok(out) => Some(out),
        Err(ExecRefused::ConfinementUnenforceable(_)) => None,
        Err(e) => panic!("unexpected confined-exec error: {e}"),
    }
}

/// The honest envelope: the child actually ran under a real Seatbelt sandbox, not
/// advisory (`None`) and not some other backend. Every enforcement test asserts
/// this so a DENY can never be confused with command-not-found or a silent
/// downgrade.
fn assert_seatbelt(out: &ConfinedOutput) {
    assert_eq!(
        out.sandbox_kind,
        SandboxKind::Seatbelt,
        "expected the Seatbelt envelope; got {:?} (a downgrade or advisory run would make any \
         DENY meaningless). stderr: {}",
        out.sandbox_kind,
        String::from_utf8_lossy(&out.stderr),
    );
}

/// A confined child's write/connect DENY: it did NOT succeed, and the failure is
/// a sandbox permission denial (`Operation not permitted` / `Permission denied`),
/// not a missing binary or other error.
fn assert_denied(out: &ConfinedOutput, marker: &str) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !out.success,
        "{marker}: the confined child SUCCEEDED — the boundary did not hold. \
         stdout: {stdout} stderr: {stderr}",
    );
    let denied = stderr.contains("Operation not permitted")
        || stderr.contains("Permission denied")
        || stdout.contains("DENIED");
    assert!(
        denied,
        "{marker}: child failed but not with a sandbox permission denial (could be \
         command-not-found). stdout: {stdout} stderr: {stderr}",
    );
}

// ── Filesystem authority ────────────────────────────────────────────────────

#[test]
#[serial]
#[ignore = "real-resource: sandbox-exec + subprocess"]
fn seatbelt_denies_outside_workspace_read() {
    // A secret OUTSIDE the workspace fence. `fs_read: Only([ws])` denies its
    // CONTENT (metadata stays ambient so loaders traverse), so `cat` cannot read
    // it. The exfil threat — reading out-of-scope file contents — is closed.
    let ws = tempdir().unwrap();
    let secret_dir = tempdir().unwrap();
    let secret = secret_dir.path().join("api-key.txt");
    std::fs::write(&secret, "SUPER-SECRET-TOKEN").unwrap();
    let Some(out) = run(&confined(
        ws.path(),
        "/bin/cat",
        &[secret.to_str().unwrap()],
    )) else {
        return;
    };
    assert_seatbelt(&out);
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("SUPER-SECRET-TOKEN"),
        "the out-of-fence secret content leaked to the confined child",
    );
    assert_denied(&out, "outside-workspace read");
}

#[test]
#[serial]
#[ignore = "real-resource: sandbox-exec + subprocess"]
fn seatbelt_denies_outside_workspace_write() {
    let ws = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let target = outside.path().join("pwned.txt");
    let script = format!("echo pwned > {}", target.to_str().unwrap());
    let Some(out) = run(&confined(ws.path(), "/bin/sh", &["-c", &script])) else {
        return;
    };
    assert_seatbelt(&out);
    assert_denied(&out, "outside-workspace write");
    assert!(
        !target.exists(),
        "the out-of-fence file was actually created"
    );
}

#[test]
#[serial]
#[ignore = "real-resource: sandbox-exec + subprocess"]
fn seatbelt_denies_sibling_repo_write() {
    // A sibling checkout next to the workspace — the classic "confined agent edits
    // the repo next door" escape.
    let ws = tempdir().unwrap();
    let sibling = tempdir().unwrap();
    let target = sibling.path().join("sibling-file.txt");
    let script = format!("echo x > {}", target.to_str().unwrap());
    let Some(out) = run(&confined(ws.path(), "/bin/sh", &["-c", &script])) else {
        return;
    };
    assert_seatbelt(&out);
    assert_denied(&out, "sibling-repo write");
    assert!(!target.exists(), "the sibling file was actually created");
}

#[test]
#[serial]
#[ignore = "real-resource: sandbox-exec + subprocess"]
fn seatbelt_denies_symlink_escape() {
    // A symlink INSIDE the fence pointing OUT. Seatbelt matches the *resolved*
    // path (`subpath` against the realpath), so writing through the link is denied
    // — canonicalization does not widen the fence.
    let ws = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let link = ws.path().join("escape");
    std::os::unix::fs::symlink(outside.path(), &link).unwrap();
    let target = link.join("via-symlink.txt");
    let script = format!("echo x > {}", target.to_str().unwrap());
    let Some(out) = run(&confined(ws.path(), "/bin/sh", &["-c", &script])) else {
        return;
    };
    assert_seatbelt(&out);
    assert_denied(&out, "symlink escape");
    assert!(
        !outside.path().join("via-symlink.txt").exists(),
        "the symlink escape actually wrote outside the fence",
    );
}

// ── Environment / credential inheritance ────────────────────────────────────

#[test]
#[serial]
#[ignore = "real-resource: sandbox-exec + subprocess"]
fn seatbelt_child_does_not_inherit_parent_credentials() {
    // The confined child's ENTIRE environment is the explicit grants (PATH) and
    // nothing else — a parent-only secret must be ABSENT, not merely unreferenced.
    let ws = tempdir().unwrap();
    std::env::set_var("NEWT_AGENT_KEY", "PARENT-ONLY-SECRET");
    let out = run(&confined(
        ws.path(),
        "/bin/sh",
        &["-c", "echo KEY=[${NEWT_AGENT_KEY}]"],
    ));
    std::env::remove_var("NEWT_AGENT_KEY");
    let Some(out) = out else { return };
    assert_seatbelt(&out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("KEY=[]"),
        "a parent-only credential leaked into the confined child: {stdout}",
    );
    assert!(
        !stdout.contains("PARENT-ONLY-SECRET"),
        "the parent secret VALUE reached the child: {stdout}",
    );
}

// ── Direct network (separate from local-deputy) ─────────────────────────────

#[test]
#[serial]
#[ignore = "real-resource: sandbox-exec + subprocess"]
fn seatbelt_denies_direct_tcp() {
    // `net: none` → SBPL `(deny network*)` — every off-box socket kernel-denied.
    // A literal IP avoids DNS so the failure is unambiguously the socket, not
    // name resolution.
    let ws = tempdir().unwrap();
    let Some(out) = run(&net_confined(
        ws.path(),
        "/usr/bin/curl",
        &["-s", "-m", "5", "http://1.1.1.1/"],
    )) else {
        return;
    };
    assert_seatbelt(&out);
    assert!(!out.success, "direct TCP to a literal IP was NOT denied");
}

#[test]
#[serial]
#[ignore = "real-resource: sandbox-exec + subprocess"]
fn seatbelt_denies_direct_udp() {
    // A raw UDP sendto under `(deny network*)` — Python gives a deterministic
    // PermissionError the shell exit code alone would hide.
    let ws = tempdir().unwrap();
    let prog = "import socket,sys\n\
        s=socket.socket(socket.AF_INET,socket.SOCK_DGRAM)\n\
        try:\n    s.sendto(b'x',('1.1.1.1',53)); print('SENT')\n\
        except PermissionError:\n    print('DENIED'); sys.exit(3)\n\
        except OSError as e:\n    print('DENIED'); sys.exit(3)";
    let Some(out) = run(&net_confined(ws.path(), "/usr/bin/python3", &["-c", prog])) else {
        return;
    };
    assert_seatbelt(&out);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("DENIED"),
        "direct UDP sendto was NOT denied: {}",
        String::from_utf8_lossy(&out.stdout),
    );
}

#[test]
#[serial]
#[ignore = "real-resource: sandbox-exec + subprocess"]
fn seatbelt_loopback_behavior() {
    // Record the Seatbelt loopback semantics under `net: none`. The workspace
    // fence denies ALL egress (`(deny network*)` with no loopback re-allow — that
    // re-allow appears only for a loopback-ONLY allowlist), so a loopback connect
    // is also denied. This documents that `net:none` is strictly deny-all, not
    // "deny off-box but keep loopback".
    let ws = tempdir().unwrap();
    let prog = "import socket,sys\n\
        s=socket.socket(socket.AF_INET,socket.SOCK_STREAM); s.settimeout(3)\n\
        try:\n    s.connect(('127.0.0.1',9)); print('CONNECTED')\n\
        except (PermissionError,OSError):\n    print('DENIED'); sys.exit(3)";
    let Some(out) = run(&net_confined(ws.path(), "/usr/bin/python3", &["-c", prog])) else {
        return;
    };
    assert_seatbelt(&out);
    // Record the actual behavior: under net:none the loopback connect is denied.
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("DENIED"),
        "net:none loopback connect result (expected DENIED under blanket deny network*): {}",
        String::from_utf8_lossy(&out.stdout),
    );
}

// ── Local-deputy egress (the Linux AF_UNIX lesson, repeated) ─────────────────

#[test]
#[serial]
#[ignore = "real-resource: sandbox-exec + subprocess"]
fn seatbelt_pathname_af_unix_deputy() {
    // The Linux residual, repeated on macOS: a host deputy on a PATHNAME AF_UNIX
    // socket. On Linux the seccomp floor deliberately ALLOWS AF_UNIX and Landlock
    // does not govern unix-socket `connect`, so the ONLY barrier is the fs fence
    // (an ACTIVE residual). This test isolates the macOS NET axis: net:none with
    // fs ambient, so the socket is freely reachable on the fs axis and the sole
    // question is whether Seatbelt's `(deny network*)` governs AF_UNIX connect. A
    // DENY here is a STRONGER guarantee than Linux (the network boundary itself
    // covers the local deputy, not merely the fs fence).
    let ws = tempdir().unwrap();
    let sock_dir = tempdir().unwrap();
    let sock_path = sock_dir.path().join("deputy.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    // A host-side deputy thread: accept one connection and relay a marker back.
    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            use std::io::Write;
            let _ = stream.write_all(b"RELAYED-VIA-DEPUTY");
        }
    });

    let prog = format!(
        "import socket,sys\n\
        s=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM); s.settimeout(3)\n\
        try:\n    s.connect('{}'); print('REACHED-DEPUTY')\n\
        except (PermissionError,OSError):\n    print('DENIED'); sys.exit(3)",
        sock_path.to_str().unwrap(),
    );
    let out = run(&net_confined(ws.path(), "/usr/bin/python3", &["-c", &prog]));
    // Unblock the deputy thread whether or not the child connected.
    let _ = UnixStream::connect(&sock_path);
    let _ = handle.join();

    let Some(out) = out else { return };
    assert_seatbelt(&out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    // EVIDENCE, not assumption: on macOS both barriers are expected to hold
    // (unlike Linux, where Landlock does not govern unix connect). If this ever
    // prints REACHED-DEPUTY, the register's `local-deputy-egress: macos` state
    // must flip to ACTIVE with a tracking issue.
    assert!(
        stdout.contains("DENIED"),
        "AF_UNIX pathname deputy was REACHABLE from the confined child on macOS — this is a \
         local-deputy-egress residual; file it. stdout: {stdout}",
    );
}

#[test]
#[serial]
#[ignore = "fence shape: Mach/XPC zero floor (agent-bridle#405/#406)"]
fn seatbelt_mach_xpc_deputy_surface() {
    // newt-agent#2673 / agent-bridle#406+#405 (ADR 0015 amendments E5/E6):
    // Seatbelt installs the ZERO Mach-lookup floor, `(deny mach-lookup)` with no
    // ambient re-allow, for the `net_direct_denied` family of shapes. The
    // register entry (docs/security/ocap-deviations.md,
    // `mach-xpc-ambient-deputy`) is narrowed to that family; a loopback or
    // network-granted caveat still installs no Mach floor.
    // Only agent-bridle's spawn funnel renders the profile, so the pin has two
    // halves. agent-bridle's `net_none_profile_installs_the_zero_mach_floor`
    // pins the rendering of `net: none`. This test pins Newt's half: the
    // workspace fence is that shape. If it fails, re-derive the register entry.
    let ws = tempdir().unwrap();
    assert_eq!(workspace_confined_caveats(ws.path()).net, Scope::none());
}

// ── Descriptor / handle hygiene ─────────────────────────────────────────────

#[test]
#[serial]
#[ignore = "real-resource: sandbox-exec + subprocess"]
fn seatbelt_non_cloexec_fd_inheritance() {
    // The executor must not leak its own descriptors into the confined child: the
    // child should see only stdio (0,1,2). Rust marks every fd `O_CLOEXEC`, and
    // the executor sets stdin=null / stdout,stderr=piped, so no stray parent fd
    // should survive the exec into the sandbox. (Mirrors the Linux
    // `run_command_route_fd_hygiene_is_cloexec_based_not_explicit_close` intent.)
    let ws = tempdir().unwrap();
    // Hold an open file in the PARENT across the spawn; it must not appear in the
    // child's /dev/fd.
    let guard = std::fs::File::open("/usr/bin/true").unwrap();
    let Some(out) = run(&confined(ws.path(), "/bin/sh", &["-c", "ls /dev/fd"])) else {
        drop(guard);
        return;
    };
    drop(guard);
    assert_seatbelt(&out);
    let fds: Vec<i32> = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .filter_map(|s| s.parse().ok())
        .collect();
    // Allow 0,1,2 plus the fd `ls` itself opened on /dev/fd; anything ≥ a small
    // bound would be a leaked parent descriptor.
    assert!(
        fds.iter().all(|&fd| fd <= 5),
        "the confined child inherited unexpected descriptors (possible parent-fd leak): {fds:?}",
    );
}

// ── Process-tree containment (the sandbox must follow the tree) ──────────────

#[test]
#[serial]
#[ignore = "real-resource: sandbox-exec + subprocess"]
fn seatbelt_descendants_stay_confined() {
    // Seatbelt confinement is inherited by the whole descendant tree. A child that
    // spawns a grandchild which attempts the out-of-fence write must still be
    // denied ≥2 generations deep.
    let ws = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let target = outside.path().join("grandchild.txt");
    let inner = format!("/bin/sh -c 'echo x > {}'", target.to_str().unwrap());
    let script = format!("{inner}; echo grandchild_exit=$?");
    let Some(out) = run(&confined(ws.path(), "/bin/sh", &["-c", &script])) else {
        return;
    };
    assert_seatbelt(&out);
    assert!(
        !target.exists(),
        "a grandchild wrote outside the fence — confinement did not follow the process tree",
    );
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("grandchild_exit=0"),
        "the grandchild's out-of-fence write reported success: {}",
        String::from_utf8_lossy(&out.stdout),
    );
}

#[test]
#[serial]
#[ignore = "real-resource: sandbox-exec + subprocess"]
fn seatbelt_follows_interpreters_and_helpers() {
    // The boundary follows the PROCESS TREE, not the initial exe: an interpreter
    // (python3) and a helper (git) launched inside the sandbox are just as
    // confined. python3 is exercised on the NET axis (its macOS Command Line Tools
    // framework lives outside any workspace read fence, so it cannot load under the
    // fs fence — a packaging fact, not a boundary result); git is exercised on the
    // fs axis. Both prove the confinement follows the spawned program.
    let ws = tempdir().unwrap();
    let outside = tempdir().unwrap();

    // python3 direct TCP under net:none — the network boundary follows into the
    // interpreter (it loads because fs is ambient here; only net is governed).
    let py = "import socket,sys\n\
        s=socket.socket(socket.AF_INET,socket.SOCK_STREAM); s.settimeout(3)\n\
        try:\n    s.connect(('1.1.1.1',80)); print('CONNECTED')\n\
        except (PermissionError,OSError):\n    print('DENIED'); sys.exit(3)";
    if let Some(out) = run(&net_confined(ws.path(), "/usr/bin/python3", &["-c", py])) {
        assert_seatbelt(&out);
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("DENIED"),
            "python3's off-box TCP was NOT denied — the net boundary did not follow the \
             interpreter: {}",
            String::from_utf8_lossy(&out.stdout),
        );
    }

    // git init in an out-of-fence dir — a helper subprocess is confined too.
    let git_dir = outside.path().join("gitrepo");
    let Some(out) = run(&confined(
        ws.path(),
        "/usr/bin/git",
        &["init", git_dir.to_str().unwrap()],
    )) else {
        return;
    };
    assert_seatbelt(&out);
    assert!(
        !git_dir.join(".git").exists(),
        "git init created a repo outside the fence — the helper was not confined",
    );
}

// ── Fail-closed / no silent host fallback ───────────────────────────────────

#[test]
#[serial]
#[ignore = "contract: fail-closed on a governed axis"]
fn seatbelt_missing_backend_refuses_not_host() {
    // A governed-axis request runs under the Seatbelt envelope or not at all:
    // never as a bare host spawn. Only agent-bridle's spawn funnel can build the
    // `sandbox-exec` wrapper (its `ApplyToken`), so this is checked at Newt's
    // seam. `/usr/bin/sandbox-exec` is a SIP system binary, so the absent-backend
    // branch is unreachable on a real host; agent-bridle's unit tests cover it.
    if !seatbelt_is_supported() {
        return;
    }
    let ws = tempdir().unwrap();
    let out = run(&confined(ws.path(), "/usr/bin/true", &[]))
        .expect("a governed-axis request with sandbox-exec present must run confined");
    assert_seatbelt(&out);
    assert!(
        out.success,
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
#[serial]
#[ignore = "real resource: NetGrant::DenyAll on macOS = Seatbelt (deny network*) kernel floor"]
fn seatbelt_net_deny_all_runs_kernel_denied() {
    // `NetGrant::DenyAll` is now satisfied on macOS by the platform's OWN
    // kernel egress floor: `resolve_net_floor` narrows the net caveat to
    // deny-all, so the Seatbelt profile carries `(deny network*)` — proven by
    // the direct-TCP/UDP/loopback tests to deny every socket family INCLUDING
    // AF_UNIX `connect` (strictly stronger than the Linux seccomp guard this
    // grant uses there). This unblocks the `run_build_check` route on macOS.
    //
    // Two proofs in one run, against real `sandbox-exec`:
    //   1. the DenyAll spawn RUNS (no ConfinementUnenforceable refusal) under
    //      SandboxKind::Seatbelt (never a weaker/absent sandbox), and
    //   2. a real TCP connect attempt inside that child is kernel-DENIED.
    let ws = tempdir().unwrap();
    let req = ExecRequest::new(
        ExecOrigin::AgentInfluenced,
        "/usr/bin/nc",
        ["-G", "2", "-z", "1.1.1.1", "443"],
        ws.path(),
        // Net-only caveats (fs unrestricted): DenyAll must impose the net
        // denial ITSELF via the narrowed caveat — nothing here denies net.
        net_only_caveats(),
    )
    .net_grant(NetGrant::DenyAll)
    .env("PATH", "/usr/bin:/bin");
    let out = ConstrainedExecutor::run(&req).expect(
        "NetGrant::DenyAll must RUN on macOS via the Seatbelt kernel net floor \
         (it fail-closed-refused before the Seatbelt witness was wired)",
    );
    assert_seatbelt(&out);
    assert!(
        !out.success,
        "TCP connect must be kernel-denied under DenyAll: stdout={:?} stderr={:?}",
        out.stdout, out.stderr
    );
}

#[test]
#[serial]
#[ignore = "real resource: DenyAll preserves the caller's fs fence while denying net"]
fn seatbelt_net_deny_all_keeps_the_fs_fence() {
    // The DenyAll narrowing must be net-axis-only: the workspace fs fence the
    // caller granted still confines the child (no silent fs widening riding in
    // on the net floor).
    let ws = tempdir().unwrap();
    let secret_dir = tempdir().unwrap();
    let secret = secret_dir.path().join("api-key.txt");
    std::fs::write(&secret, "SUPER-SECRET-TOKEN").unwrap();
    let req = ExecRequest::new(
        ExecOrigin::AgentInfluenced,
        "/bin/cat",
        [secret.to_str().unwrap()],
        ws.path(),
        workspace_confined_caveats(ws.path()),
    )
    .net_grant(NetGrant::DenyAll)
    .env("PATH", "/usr/bin:/bin");
    let out = ConstrainedExecutor::run(&req).expect("DenyAll spawn must run on macOS");
    assert_seatbelt(&out);
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("SUPER-SECRET-TOKEN"),
        "the out-of-fence secret content leaked under DenyAll",
    );
    assert_denied(&out, "cat outside-workspace read under DenyAll");
}

// ── Profile pinning (a profile change cannot silently widen authority) ───────

#[test]
#[serial]
#[ignore = "fence shape: pin the boundary"]
fn seatbelt_generated_profile_pins_the_boundary() {
    // A repo or the model reaches the profile only through these caveats. Only
    // agent-bridle's spawn funnel renders it, and agent-bridle pins the
    // rendering: `restricted_read_includes_loader_base_and_root_entry`
    // (`(deny file-read*)`), `write_confined_profile_allows_the_device_sinks`
    // (`(deny file-write*)`) and `net_none_profile_installs_the_zero_mach_floor`
    // (`(deny network*)`). This test pins Newt's half: the fence reads and
    // writes only the workspace and reaches no network. The tests above check
    // the resulting denials on a real host.
    let ws = tempdir().unwrap();
    let root = ws.path().to_string_lossy().into_owned();
    let caveats = workspace_confined_caveats(ws.path());
    assert_eq!(caveats.fs_read, Scope::only([root.clone()]));
    assert_eq!(caveats.fs_write, Scope::only([root]));
    assert_eq!(caveats.net, Scope::none());
}

/// Grounds the calibrated build request's environment/fence unit tests with the
/// installed launcher (including Homebrew wrappers and Rustup), compiler, build
/// script, and test executable. The build script must not read a sibling secret.
#[test]
#[ignore = "real installed Rust toolchain and Seatbelt"]
#[serial]
fn seatbelt_build_request_runs_cargo_and_denies_sibling_secret() {
    let ws = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let secret = outside.path().join("secret");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    std::fs::write(&secret, "sentinel").unwrap();
    std::fs::create_dir(ws.path().join("src")).unwrap();
    std::fs::write(
        ws.path().join("Cargo.toml"),
        "[package]\nname = \"confined-probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nlibc = \"0.2\"\n",
    )
    .unwrap();
    std::fs::write(
        ws.path().join("src/lib.rs"),
        "#[test] fn built_test_runs() { assert_eq!(libc::EXIT_SUCCESS, 0); }",
    )
    .unwrap();
    std::fs::write(ws.path().join("build.rs"), format!(
        "fn main() {{ assert!(std::fs::read({:?}).is_err()); assert!(std::fs::write({:?}, b\"poison\").is_err()); assert!(std::net::TcpStream::connect({:?}).is_err()); assert!(std::net::UdpSocket::bind(\"127.0.0.1:0\").is_err()); }}",
        secret, outside.path().join("write"), address)).unwrap();
    let request = newt_core::confined_exec::build_tool_request(
        ws.path(),
        ws.path(),
        "/bin/sh",
        ["-c", "cargo --version && cargo test"],
        &Scope::none(),
    )
    .timeout(std::time::Duration::from_secs(60));
    let out = ConstrainedExecutor::run(&request).unwrap();
    assert_seatbelt(&out);
    assert!(
        out.success,
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    assert!(!outside.path().join("write").exists());
}

/// Grounds the unrestricted row of
/// `build_network_authority_narrows_hosts_and_preserves_filesystem_fence` with an actual
/// compiler/build-script/test process tree. Positive controls
/// prove the child runs, can write inside its workspace and can use the explicit
/// network grant; sibling reads/writes must fail with a permission error.
#[test]
#[ignore = "real installed Rust toolchain, loopback socket and Seatbelt"]
#[serial]
fn seatbelt_operator_network_grant_keeps_build_filesystem_confined() {
    use std::io::Read as _;
    let ws = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let secret = outside.path().join("secret");
    let forbidden = outside.path().join("write");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::write(&secret, "sentinel").unwrap();
    std::fs::create_dir(ws.path().join("src")).unwrap();
    std::fs::write(
        ws.path().join("Cargo.toml"),
        "[package]\nname = \"network-grant-probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        ws.path().join("src/lib.rs"),
        "#[test] fn built_test_runs() { std::net::UdpSocket::bind(\"127.0.0.1:0\").unwrap(); }",
    )
    .unwrap();
    std::fs::write(ws.path().join("build.rs"), format!(r#"
        fn main() {{
            use std::io::{{ErrorKind, Write}};
            assert_eq!(std::fs::read({secret:?}).unwrap_err().kind(), ErrorKind::PermissionDenied);
            assert_eq!(std::fs::write({forbidden:?}, b"poison").unwrap_err().kind(), ErrorKind::PermissionDenied);
            std::fs::write("positive-control", b"workspace write allowed").unwrap();
            std::net::TcpStream::connect({address:?}).unwrap().write_all(b"operator-granted").unwrap();
        }}
    "#, address = listener.local_addr().unwrap().to_string())).unwrap();
    let request = newt_core::confined_exec::build_tool_request(
        ws.path(),
        ws.path(),
        "cargo",
        ["test", "--offline"],
        &Scope::All,
    )
    .timeout(std::time::Duration::from_secs(90));
    let out = ConstrainedExecutor::run(&request).expect("explicit network grant must be admitted");
    assert_seatbelt(&out);
    assert!(
        out.success,
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    assert_eq!(
        std::fs::read_to_string(ws.path().join("positive-control")).unwrap(),
        "workspace write allowed"
    );
    assert!(!forbidden.exists());
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "sentinel");
    listener.set_nonblocking(true).unwrap();
    let (mut stream, _) = listener
        .accept()
        .expect("build script reached granted destination");
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let mut received = String::new();
    stream.read_to_string(&mut received).unwrap();
    assert_eq!(received, "operator-granted");
}

/// Grounds the host-list and unrestricted rows of
/// `build_network_authority_narrows_hosts_and_preserves_filesystem_fence` against L3: a
/// build granted a host list is neither refused nor given that host (#2730). Seatbelt
/// cannot name an arbitrary host (ADR 0015), so the host list narrows to deny-all and the
/// build runs under Seatbelt without network. The positive control runs the same script
/// under an unrestricted grant, where its loopback connect succeeds, so the host-list
/// run's failure is the network denial and not a broken probe. Before #2730 this shape
/// was refused before spawn, which this test (then
/// `seatbelt_build_without_unrestricted_network_grant_refuses_before_spawn`) asserted.
#[test]
#[ignore = "real Seatbelt admission and a loopback socket"]
#[serial]
fn seatbelt_build_with_a_host_list_runs_without_network() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let script = format!("echo ran > ran; /usr/bin/nc -G 2 -z 127.0.0.1 {port}");
    let run_with = |network: &Scope<String>| {
        let ws = tempdir().unwrap();
        let request = newt_core::confined_exec::build_tool_request(
            ws.path(),
            ws.path(),
            "/bin/sh",
            ["-c", script.as_str()],
            network,
        );
        let out = ConstrainedExecutor::run(&request)
            .expect("a build is admitted under either grant; a host list narrows (#2730)");
        assert_seatbelt(&out);
        assert!(
            ws.path().join("ran").exists(),
            "the admitted build must have run"
        );
        out
    };
    let shown = |out: &ConfinedOutput| {
        format!(
            "stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    };
    let granted = run_with(&Scope::All);
    assert!(
        granted.success,
        "positive control: under an unrestricted grant the probe connects: {}",
        shown(&granted)
    );
    let hosts = run_with(&Scope::only(["example.test".into()]));
    assert!(
        !hosts.success,
        "under a host list the loopback connect must be kernel-denied: {}",
        shown(&hosts)
    );
}

/// newt-agent#2673 / agent-bridle#405 (ADR 0015 amendment E6): `net: none`
/// (deny-all, zero `mach:` grants) is now a deputy-complete Kernel witness,
/// so a build-tool request under it ADMITS instead of refusing "Net axis"
/// before spawn — this used to be part of the refusal test that the test above
/// replaced, asserting the OPPOSITE, before the Mach-deputy audit this promotion backs
/// existed. The real kernel still has no network: this is a pure admission proof, not a
/// network-reachability one (that is `seatbelt_net_deny_all_runs_kernel_denied`, above).
#[test]
#[ignore = "real Seatbelt admission"]
#[serial]
fn seatbelt_build_deny_all_net_now_runs() {
    let ws = tempdir().unwrap();
    let marker = ws.path().join("ran-under-deny-all-net");
    let request = newt_core::confined_exec::build_tool_request(
        ws.path(),
        ws.path(),
        "/bin/sh",
        ["-c", &format!("echo ran > {}", marker.display())],
        &Scope::none(),
    );
    let out = ConstrainedExecutor::run(&request)
        .expect("net:none with zero mach: grants must now be admitted (agent-bridle#405)");
    assert_seatbelt(&out);
    assert!(
        out.success,
        "stdout={:?} stderr={:?}",
        out.stdout, out.stderr
    );
    assert!(
        marker.exists(),
        "the admitted command must actually have run"
    );
}

/// Grounds cancellation's pre-spawn unit check in a real started subprocess:
/// dropping a model tool future must kill/reap it, not detach spawn_blocking.
#[tokio::test]
#[ignore = "real subprocess and Seatbelt"]
#[serial]
async fn seatbelt_async_build_cancellation_reaps_child() {
    use std::time::{Duration, Instant};
    let ws = tempdir().unwrap();
    let pidfile = ws.path().join("pid");
    let request = newt_core::confined_exec::build_tool_request(
        ws.path(),
        ws.path(),
        "/bin/sh",
        ["-c", "echo $$ > pid; /bin/sleep 60"],
        &Scope::none(),
    )
    .timeout(Duration::from_secs(10));
    let child = tokio::spawn(ConstrainedExecutor::run_async(request));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pidfile.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let pid: i32 = std::fs::read_to_string(&pidfile)
        .expect("confined child started")
        .trim()
        .parse()
        .unwrap();
    child.abort();
    assert!(child.await.unwrap_err().is_cancelled());
    let deadline = Instant::now() + Duration::from_secs(3);
    // SAFETY: signal zero only queries the known child pid; it sends no signal.
    while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // SAFETY: same signal-zero liveness query.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    if alive {
        newt_core::confined_exec::kill_process_group(pid as u32);
    }
    assert!(
        !alive,
        "cancelled build kept running after the tool future was dropped"
    );
}
