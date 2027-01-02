use super::*;

/// #3276: an approved dispatcher must name its ungranted child before any
/// pipeline stage runs. The I/O probe keeps this regression entirely mocked.
#[cfg(feature = "confine")]
#[cfg(any(not(windows), feature = "windows-appcontainer"))]
#[tokio::test]
async fn descendant_exec_3276_requires_child_grant() {
    use crate::Scope;
    use std::sync::{atomic::Ordering, Arc};
    let probe = Arc::new(super::command_probe::Probe::default());
    super::command_probe::IO
        .scope(probe.clone(), async {
            for command in [
                "git ls-files '*.rs' | xargs wc -l | sort -nr | head -10",
                "find . -name '*.rs' -exec wc -l {} + | sort -nr | head -10",
                "printf '%s' \"$(find . -exec wc -l {} +)\"",
            ] {
                let mut caveats = crate::config::ToolPermissions::default().to_caveats("workspace");
                caveats.exec = Scope::only(
                    ["git", "xargs", "find", "sort", "head", "printf"].map(str::to_string),
                );
                let args = serde_json::json!({"cmd": command, "cwd": "workspace"});
                let denied = super::shell::dispatch_bridled_shell(args.clone(), &caveats, None)
                    .await
                    .unwrap();
                assert!(envelope_denied(&denied), "{command}: {denied}");
                let requests = exec_denial_requests(&denied).expect("promptable child denial");
                assert_eq!(requests.len(), 1);
                assert_eq!(requests[0].target, "wc");
                assert!(
                    denied_run_command_result(&denied, false)
                        .contains(r#"request_permissions(capability="exec", target="wc""#),
                    "{denied}"
                );
                assert_eq!(probe.confined.load(Ordering::SeqCst), 0);

                if let Scope::Only(allowed) = &mut caveats.exec {
                    allowed.insert("wc".into());
                }
                let granted = super::shell::dispatch_bridled_shell(args, &caveats, None)
                    .await
                    .unwrap();
                assert_eq!(granted["exit_code"], 0, "{granted}");
                assert!(!envelope_denied(&granted));
                assert_eq!(probe.confined.swap(0, Ordering::SeqCst), 1);
            }
        })
        .await;
}

/// #1599. The confined shell must still deny direct network sockets
/// under an empty network grant. Real-resource coverage for ShellTool.
#[cfg(target_os = "linux")]
#[tokio::test]
#[cfg(feature = "confine")]
async fn run_command_child_under_net_none_cannot_open_a_socket_b1() {
    // Restricted-exec proofs must not inherit another test's temporary engine.
    let _env = super::disable_ocap_tests::env_lock().await;
    let _engine = super::disable_ocap_tests::EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    if !crate::confined_exec::kernel_fs_fence_available()
        || !std::path::Path::new("/usr/bin/python3").exists()
    {
        return;
    }
    let caveats = newt_policy::caveats::Caveats {
        exec: newt_policy::caveats::Scope::only(["python3".to_string()]),
        net: newt_policy::caveats::Scope::none(),
        ..newt_policy::caveats::Caveats::top()
    };
    let envelope = super::shell::dispatch_bridled_shell(
            serde_json::json!({
                "cmd": r#"python3 -c "import socket; socket.socket(socket.AF_INET, socket.SOCK_DGRAM)""#,
                "cwd": "."
            }),
            &caveats,
            None,
        )
        .await
        .expect("dispatch");
    // The confined path must actually have been taken (else the floor never ran).
    assert_eq!(
        envelope["sandbox_kind"], "landlock",
        "run_command child must be kernel-confined: {envelope}"
    );
    // AF_INET socket creation is seccomp-denied → PermissionError → exit 1.
    assert_ne!(
        envelope["exit_code"], 0,
        "run_command under net:none must deny the child's AF_INET socket (b1): {envelope}"
    );
}

/// #1599. A denied-network shell must also deny new local sockets.
/// Check creation only. This fixture never binds or contacts a host service.
#[cfg(all(target_os = "linux", feature = "confine"))]
#[tokio::test]
async fn run_command_denies_new_local_sockets_under_net_none() {
    // Restricted-exec proofs must not inherit another test's temporary engine.
    let _env = super::disable_ocap_tests::env_lock().await;
    let _engine = super::disable_ocap_tests::EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    if !crate::confined_exec::kernel_fs_fence_available()
        || !std::path::Path::new("/usr/bin/python3").exists()
    {
        return;
    }
    let caveats = newt_policy::caveats::Caveats {
        exec: newt_policy::caveats::Scope::only(["python3".to_string()]),
        net: newt_policy::caveats::Scope::none(),
        ..newt_policy::caveats::Caveats::top()
    };
    let cmd = r#"python3 -c "import socket; socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)""#;
    let envelope = super::shell::dispatch_bridled_shell(
        serde_json::json!({"cmd": cmd, "cwd": "."}),
        &caveats,
        None,
    )
    .await
    .expect("dispatch");
    assert_eq!(
        envelope["sandbox_kind"], "landlock",
        "child must be kernel-confined: {envelope}"
    );
    assert_eq!(envelope["exit_code"], 1, "{envelope}");
    assert!(
        envelope["stderr"]
            .as_str()
            .is_some_and(|err| err.contains("PermissionError")),
        "expected a kernel denial, got {envelope}"
    );
}

/// Closure-proof: as of agent-bridle 0.8 (`agent-bridle-fdguard`,
/// `deny_inherited_fds`), the run_command route's safe-subset spawner now
/// `CLOSE_RANGE_CLOEXEC`-marks ambient descriptors before exec, closing the
/// asymmetry this test used to document against the CLOEXEC-only `set_cloexec`
/// hygiene of 0.7.x. A deliberately-NON-CLOEXEC descriptor is now closed, the
/// same guarantee the `NetGrant::DenyAll` `newt-net-guard` route's explicit
/// `close_range(3,~0)` already gave. This is bridle getting better, not newt
/// getting worse — see `docs/security/ocap-deviations.md`'s `local-deputy-egress`
/// entry, updated to match.
#[cfg(target_os = "linux")]
#[tokio::test]
#[cfg(feature = "confine")]
async fn run_command_route_fd_hygiene_is_cloexec_based_via_fdguard() {
    use std::os::fd::AsRawFd;
    if !crate::confined_exec::kernel_fs_fence_available() {
        return;
    }
    // A marker fd with CLOEXEC deliberately CLEARED (the case std never
    // produces, but a raw-libc caller could).
    let marker = std::fs::File::open("/dev/null").expect("open /dev/null");
    let fd = marker.as_raw_fd();
    // SAFETY: fcntl on a valid owned fd; clears the close-on-exec flag.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
    }
    if !std::path::Path::new("/usr/bin/python3").exists() {
        return;
    }
    let caveats = newt_policy::caveats::Caveats {
        exec: newt_policy::caveats::Scope::only(["python3".to_string()]),
        net: newt_policy::caveats::Scope::none(),
        ..newt_policy::caveats::Caveats::top()
    };
    let cmd = format!(
        r#"python3 -c "import os; print('FD-INHERITED' if os.path.exists('/proc/self/fd/{fd}') else 'fd-closed')""#
    );
    let envelope = super::shell::dispatch_bridled_shell(
        serde_json::json!({"cmd": cmd, "cwd": "."}),
        &caveats,
        None,
    )
    .await
    .expect("dispatch");
    drop(marker);
    let stdout = envelope["stdout"].as_str().unwrap_or_default().to_string();
    // Ground truth (agent-bridle 0.8+): `agent-bridle-fdguard` CLOSE_RANGE_CLOEXEC-
    // marks ambient descriptors before exec, so even a deliberately-NON-CLOEXEC
    // fd is closed in the run_command child. Skipped-outcome tolerated where the
    // confined spawn could not run.
    if envelope["sandbox_kind"] == "landlock" {
        assert!(
            stdout.contains("fd-closed"),
            "expected fdguard to close a non-CLOEXEC fd in the run_command child \
                 (agent-bridle 0.8 `deny_inherited_fds`): {envelope}"
        );
    }
}

/// step-7.1a / invariant 9: the host-shell child must NOT inherit the two
/// authority switches. An ambient `NEWT_DISABLE_OCAP=1` / `NEWT_FULL_ACCESS=1`
/// (from a wrapper/pod, or this process's own Yolo lane) would otherwise flow
/// into the child and let it re-assert authority the session did not grant.
/// `env_remove` marks the var absent in the child's env plan (`get_envs` →
/// `(key, None)`); this asserts both are so marked. Fails on any code path
/// that builds the child without the `env_remove` calls.
#[cfg(not(windows))]
#[test]
fn host_shell_command_strips_authority_env() {
    let c = host_shell_command(super::shell::ShellRoute::BashSh, false, "true", "/tmp").unwrap();
    let removed: Vec<String> = c
        .as_std()
        .get_envs()
        .filter(|(_, v)| v.is_none())
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    // #8: newt's WHOLE control plane is excised — every authority switch and
    // every newt-owned secret, not just the two OCAP flags. A regression that
    // drops any one of them re-opens the authority-survives-one-hop /
    // secret-leak hole.
    for key in CHILD_STRIPPED_AUTHORITY_ENV {
        assert!(
            removed.iter().any(|k| k == key),
            "{key} not stripped from the host-shell child; env plan: {removed:?}"
        );
    }
    // The specific credential-grade + Yolo-deriving switches, named so the
    // intent is legible in the test, not just the loop.
    for critical in [
        "NEWT_UNSAFE_HOST_EXEC",
        "NEWT_AMBIENT",
        "NEWT_AGENT_KEY",
        "NEWT_OPERATOR_KEY",
        "NEWT_TOKEN_PASSPHRASE",
        "NEWT_CONFIG_DIR",
        "NEWT_CONFIG",
    ] {
        assert!(
            removed.iter().any(|k| k == critical),
            "{critical} must never reach a host-shell child"
        );
    }
    // #2876: named, because the loop above passes for any list contents.
    for kept in ["NEWT_FLIGHT_RECORDER", "NEWT_DENIAL_JOURNAL"] {
        assert!(
            !removed.iter().any(|k| k == kept),
            "{kept} must still reach a host-shell child"
        );
    }
}

#[test]
fn envelope_denied_reads_structured_flag_only() {
    assert!(envelope_denied(&serde_json::json!({"denied": true})));
    assert!(!envelope_denied(&serde_json::json!({"denied": false})));
    assert!(!envelope_denied(&serde_json::json!({})));
    // A non-bool `denied` is treated as not-denied, never a panic.
    assert!(!envelope_denied(&serde_json::json!({"denied": "yes"})));
}

#[test]
fn envelope_denial_reason_joins_or_falls_back() {
    let multi = serde_json::json!({
        "denials": [
            {"kind": "exec", "target": "rm", "reason": "exec rm denied"},
            {"kind": "open", "target": "/etc/shadow", "reason": "open denied"}
        ]
    });
    assert_eq!(
        envelope_denial_reason(&multi),
        "exec rm denied; open denied"
    );
    // Missing or empty denials → the generic message, never a panic.
    let generic = "denied: the capability leash refused an operation";
    assert_eq!(envelope_denial_reason(&serde_json::json!({})), generic);
    assert_eq!(
        envelope_denial_reason(&serde_json::json!({"denials": []})),
        generic
    );
    // Entries without a string `reason` are skipped.
    assert_eq!(
        envelope_denial_reason(&serde_json::json!({"denials": [{"kind": "exec"}]})),
        generic
    );
}

/// #775 (§2.5): denial recovery uses the BARE command target(s), never the
/// reason sentence. Stuffing the full reason into the former notice's
/// `'{target}'` field produced the
/// field-report garble `capability denied: exec does not permit '<whole
/// reason sentence>'`.
#[test]
fn denial_recovery_uses_bare_targets_not_reason_sentences() {
    let one = serde_json::json!({
        "denied": true,
        "denials": [{
            "kind": "exec",
            "target": "export",
            "reason": "exec of \"export\" is not within the granted authority"
        }]
    });
    let hints = denial_recovery_hints(&one).unwrap();
    assert_eq!(hints, [denial_recovery_hint("exec", "export")]);
    // It is the bare command — NEVER the reason sentence (which, in the
    // `'{target}'` slot, was the nested garble).
    assert!(!hints[0].contains("is not within the granted authority"));
    let multi = serde_json::json!({
        "denials": [
            {"kind": "exec", "target": "export", "reason": "r"},
            {"kind": "exec", "target": "set", "reason": "r"}
        ]
    });
    assert_eq!(
        denial_recovery_hints(&multi).unwrap(),
        [
            denial_recovery_hint("exec", "export"),
            denial_recovery_hint("exec", "set")
        ]
    );
    assert!(denial_recovery_hints(&serde_json::json!({})).is_none());
}

#[test]
fn host_of_url_extracts_hosts_conservatively() {
    assert_eq!(host_of_url("https://docs.rs/serde"), Some("docs.rs".into()));
    assert_eq!(host_of_url("http://Docs.RS"), Some("docs.rs".into()));
    assert_eq!(
        host_of_url("https://user:pw@example.com:8443/p?q#f"),
        Some("example.com".into())
    );
    assert_eq!(host_of_url("https://[::1]:8080/x"), Some("::1".into()));
    // Unparseable / non-http inputs skip the pre-check (None) rather
    // than guessing — enforcement stays with the leash either way.
    assert_eq!(host_of_url("not a url"), None);
    assert_eq!(host_of_url("ftp://example.com"), None);
    assert_eq!(host_of_url("https:///path-only"), None);
}

#[test]
fn exec_denial_requests_lifts_only_pure_exec_envelopes() {
    // The promptable case: every entry is an exec denial with a target;
    // preserve exact paths while retaining intentionally bare-name requests.
    let exec_only = serde_json::json!({
        "denied": true,
        "denials": [
            {"kind": "exec", "target": "/usr/bin/npm", "reason": "exec npm denied"},
            {"kind": "exec", "target": "node", "reason": "exec node denied"}
        ]
    });
    let reqs = exec_denial_requests_with(&exec_only, |_| true).expect("promptable");
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].tool, "run_command");
    assert_eq!(reqs[0].kind, DenialKind::Exec);
    assert_eq!(
        reqs[0].target, "/usr/bin/npm",
        "the prompt must grant the executable that was actually denied"
    );
    assert_eq!(reqs[0].reason, "exec npm denied");
    assert_eq!(reqs[1].target, "node");

    // A non-exec entry anywhere keeps the standard denial: mapping an
    // opaque `open` onto an fs axis would over-grant.
    let mixed = serde_json::json!({
        "denials": [
            {"kind": "exec", "target": "npm", "reason": "r"},
            {"kind": "open", "target": "/etc/shadow", "reason": "r"}
        ]
    });
    assert!(exec_denial_requests(&mixed).is_none());

    // Missing/empty pieces are never promptable.
    assert!(exec_denial_requests(&serde_json::json!({})).is_none());
    assert!(exec_denial_requests(&serde_json::json!({"denials": []})).is_none());
    let empty_target = serde_json::json!({
        "denials": [{"kind": "exec", "target": "", "reason": "r"}]
    });
    assert!(exec_denial_requests(&empty_target).is_none());
    let no_target = serde_json::json!({
        "denials": [{"kind": "exec", "reason": "r"}]
    });
    assert!(exec_denial_requests(&no_target).is_none());

    // #1150: a STRUCTURAL refusal must NOT be promptable — offering a grant
    // for `$(` (which the engine cannot interpret) is a grant->denial
    // contradiction. The exact reason strings are agent-bridle's
    // Refusal::Display output (verified against parse.rs).
    let dynamic = serde_json::json!({
        "denied": true,
        "denials": [{
            "kind": "exec",
            "target": "command/arithmetic substitution `$(`",
            "reason": "refused by design: command/arithmetic substitution `$(` is a \
                       dynamic construct the confined shell does not interpret (use the \
                       embedder's unbridled/--yolo path for a full shell)"
        }]
    });
    assert!(
        exec_denial_requests(&dynamic).is_none(),
        "structural refusal must not offer a grant menu (#1150)"
    );
    let unsupported = serde_json::json!({
        "denials": [{
            "kind": "exec",
            "target": "heredoc/herestring `<<`",
            "reason": "not yet supported by the confined shell engine: \
                       heredoc/herestring `<<` (tracked on agent-bridle#34)"
        }]
    });
    assert!(exec_denial_requests(&unsupported).is_none());
    // A genuine authority denial (not structural) STAYS promptable.
    let authority = serde_json::json!({
        "denials": [{"kind": "exec", "target": "cargo",
                     "reason": "exec of \"cargo\" is not within the granted authority"}]
    });
    assert!(exec_denial_requests(&authority).is_some());
}

#[test]
fn exact_executable_grants_preserve_interpreter_prompt_and_recovery_target() {
    let target = "/opt/test-venv/bin/python";
    let envelope = serde_json::json!({"denials": [{
        "kind": "exec", "target": target, "reason": "interpreter denied"
    }]});
    assert_eq!(
        exec_denial_requests_with(&envelope, |_| true).unwrap()[0].target,
        target
    );
    assert!(
        denied_run_command_result(&envelope, false).contains(&format!("target=\"{target}\"")),
        "recovery must request the same exact executable"
    );
}

/// #905: a NET denial envelope (agent-bridle #196 shape) lifts to a per-host
/// net PermissionRequest; the target is the CONNECT host verbatim (no
/// basename mangling). Non-net / mixed / empty batches stay flat.
#[test]
fn net_denial_requests_lifts_only_pure_net_envelopes() {
    let net_only = serde_json::json!({
        "denied": true,
        "denials": [
            {"kind": "net", "target": "github.com", "reason": "net does not permit 'github.com'"},
            {"kind": "net", "target": "api.github.com", "reason": "net does not permit 'api.github.com'"}
        ]
    });
    let reqs = net_denial_requests(&net_only).expect("promptable");
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].tool, "run_command");
    assert_eq!(reqs[0].kind, DenialKind::Net);
    assert_eq!(
        reqs[0].target, "github.com",
        "host verbatim, not a basename"
    );
    assert_eq!(reqs[0].reason, "net does not permit 'github.com'");
    assert_eq!(reqs[1].target, "api.github.com");

    // A non-net entry anywhere → not net-promptable (exec lifter handles exec).
    let mixed = serde_json::json!({
        "denials": [
            {"kind": "net", "target": "github.com", "reason": "r"},
            {"kind": "exec", "target": "npm", "reason": "r"}
        ]
    });
    assert!(net_denial_requests(&mixed).is_none());
    // Exec-only is not net-promptable; empty/missing targets never are.
    let exec_only = serde_json::json!({"denials": [{"kind": "exec", "target": "npm"}]});
    assert!(net_denial_requests(&exec_only).is_none());
    assert!(net_denial_requests(&serde_json::json!({"denials": []})).is_none());
    let empty_target = serde_json::json!({"denials": [{"kind": "net", "target": ""}]});
    assert!(net_denial_requests(&empty_target).is_none());
}

#[test]
fn denials_name_the_exact_recovery_call() {
    // #1160: the model shouldn't infer parameters the harness holds — a
    // denial carries the copy-pasteable request_permissions(...) call.
    let fs = denied_fs_result("fs_write", "/etc/hosts");
    assert!(
        fs.contains(r#"request_permissions(capability="fs_write", target="/etc/hosts""#),
        "{fs}"
    );
    let hint = denial_recovery_hint("exec", "cargo");
    assert!(
        hint.contains(r#"capability="exec""#) && hint.contains(r#"target="cargo""#),
        "{hint}"
    );
}

#[test]
fn denial_recovery_preserves_net_and_exec_axes_in_mixed_batches() {
    let net = serde_json::json!({"denials": [{"kind": "net", "target": "github.com"}]});
    assert_eq!(
        denial_recovery_hints(&net).unwrap(),
        [denial_recovery_hint("net", "github.com")]
    );
    let exec = serde_json::json!({"denials": [{"kind": "exec", "target": "rm"}]});
    assert_eq!(
        denial_recovery_hints(&exec).unwrap(),
        [denial_recovery_hint("exec", "rm")]
    );
    let mixed = serde_json::json!({
        "denials": [{"kind": "net", "target": "h"}, {"kind": "exec", "target": "rm"}]
    });
    assert_eq!(
        denial_recovery_hints(&mixed).unwrap(),
        [
            denial_recovery_hint("net", "h"),
            denial_recovery_hint("exec", "rm")
        ]
    );
    assert!(denial_recovery_hints(&serde_json::json!({})).is_none());
}

/// #2759: fence advice follows a blocked write in trusted denial metadata;
/// exec/read misses, unrelated paths and forged stdout are not fence evidence.
#[test]
fn adoption_2759_notice_uses_only_blocked_write_denials() {
    let (_temp, policy, unrelated) = crate::worktree_adoption::tests::fixture(false);
    let original = policy.worktree.parent().unwrap().join("main");
    let cwd = original.to_str().unwrap();
    for (kind, reason, target, expected) in [
        (
            "open",
            "denied: write of sentinel",
            original.join("sentinel"),
            true,
        ),
        (
            "open",
            "denied: write of sentinel",
            std::path::PathBuf::from("sentinel"),
            true,
        ),
        ("fs_write", "write denied", original.join("sentinel"), true),
        // #2759 round 2: wildcards in actual path components still refuse;
        // the Windows canonical prefix's '?' is not a path-component glob.
        (
            "open",
            "denied: write of sentinel",
            original.join("sent?nel"),
            false,
        ),
        (
            "open",
            "denied: write of sentinel",
            original.join("*.rs"),
            false,
        ),
        (
            "open",
            "denied: write of sentinel",
            original.join("[ab].rs"),
            false,
        ),
        (
            "open",
            "denied: read of sentinel",
            original.join("sentinel"),
            false,
        ),
        (
            "exec",
            "denied: write of sentinel",
            original.join("sentinel"),
            false,
        ),
        ("open", "run cancelled", original.join("sentinel"), false),
        (
            "open",
            "denied: write of sentinel",
            policy.worktree.join("sentinel"),
            false,
        ),
        (
            "open",
            "denied: write of sentinel",
            unrelated.join("sentinel"),
            false,
        ),
    ] {
        let envelope = serde_json::json!({"denied":true, "denials":[
            {"kind":kind, "reason":reason, "target":target},
            {"kind":"exec", "reason":"exec denied", "target":"rm"}
        ]});
        assert_eq!(
            shell::worktree_denial_notice(Some(&policy), &envelope, cwd).is_some(),
            expected,
            "{envelope}"
        );
        assert!(shell::worktree_denial_notice(None, &envelope, cwd).is_none());
    }
    let output = serde_json::json!({"exit_code":1, "stdout":policy.notice(), "stderr":"denied: write of sentinel", "denials":[]});
    assert!(shell::worktree_denial_notice(Some(&policy), &output, cwd).is_none());
}

/// Restores the process's `$SHELL` when a test that rewrites it ends, so no other test sees it.
#[cfg(not(windows))]
struct ShellVar(Option<String>);
#[cfg(not(windows))]
impl ShellVar {
    fn save() -> Self {
        Self(std::env::var("SHELL").ok())
    }
}
#[cfg(not(windows))]
impl Drop for ShellVar {
    fn drop(&mut self) {
        match &self.0 {
            Some(v) => crate::process_env::set_var("SHELL", v),
            None => crate::process_env::remove_var("SHELL"),
        }
    }
}

/// The argv of the host-shell child as `(program, args)`.
#[cfg(not(windows))]
fn host_argv(fallback: bool) -> (String, Vec<String>) {
    let c = host_shell_command(
        super::shell::ShellRoute::BashSh,
        fallback,
        "echo hi",
        "/tmp",
    )
    .unwrap();
    let c = c.as_std();
    (
        c.get_program().to_string_lossy().into_owned(),
        c.get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect(),
    )
}

/// #978: every posture but `--ambient` builds the argv it always did: `bash -c` (`sh -c`
/// as the not-found fallback) with the portable `which` helper. `--yolo --full-access`
/// and the unsafe-host-exec lane are among them, whatever `$SHELL` says.
#[cfg(not(windows))]
#[test]
fn non_ambient_postures_keep_bash_dash_c() {
    let _env = crate::process_env::lock();
    let _shell = ShellVar::save();
    crate::process_env::set_var("SHELL", "/usr/bin/zsh");
    for pin in [
        crate::launch_authority::ScopedAuthority::new(false, false),
        crate::launch_authority::ScopedAuthority::new(true, false),
        crate::launch_authority::ScopedAuthority::new(false, true),
        // The pair is not `--ambient`.
        crate::launch_authority::ScopedAuthority::new(true, true),
    ] {
        let (program, args) = host_argv(false);
        assert_eq!(program, "bash");
        assert_eq!(args.len(), 2);
        assert_eq!(args[0], "-c");
        assert_eq!(
            args[1],
            crate::ambient_shell::with_posix_command_discovery("echo hi")
        );
        let (program, args) = host_argv(true);
        assert_eq!((program.as_str(), args[0].as_str()), ("sh", "-c"));
        drop(pin);
    }
}

/// #978: under `--ambient`, `run_command` runs the operator's login shell, login and
/// interactive for the shells that read their rc there.
#[cfg(not(windows))]
#[test]
fn the_ambient_posture_runs_the_operators_login_shell() {
    let _env = crate::process_env::lock();
    let _shell = ShellVar::save();
    let _pin = crate::launch_authority::ScopedAuthority::ambient();
    // The login shell must be a file on this host, so each one is a stand-in file.
    let dir = tempfile::tempdir().unwrap();
    let stand_in = |name: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        path.to_string_lossy().into_owned()
    };
    for (name, flags) in [
        ("zsh", vec!["-l", "-i", "-c"]),
        ("bash", vec!["-l", "-i", "-c"]),
        ("dash", vec!["-l", "-c"]),
    ] {
        let shell = stand_in(name);
        crate::process_env::set_var("SHELL", &shell);
        let (program, args) = host_argv(false);
        assert_eq!(program, shell);
        assert_eq!(args[..flags.len()], flags[..], "{shell}");
        assert_eq!(
            *args.last().unwrap(),
            crate::ambient_shell::with_posix_command_discovery("echo hi")
        );
    }
    // fish (or any non-POSIX shell) is not run: `/bin/sh -c`, like the POSIX guidance says.
    let fish = stand_in("fish");
    crate::process_env::set_var("SHELL", &fish);
    let (program, args) = host_argv(false);
    assert_eq!((program.as_str(), args[0].as_str()), ("/bin/sh", "-c"));
    // Not found: the existing retry runs /bin/sh -c.
    let (program, args) = host_argv(true);
    assert_eq!((program.as_str(), args[0].as_str()), ("/bin/sh", "-c"));
}

/// #978 fail-closed: an unset or relative `$SHELL` under `--ambient` runs `/bin/sh -c`,
/// never a path the agent could have planted in the workspace.
#[cfg(not(windows))]
#[test]
fn the_ambient_posture_with_no_trustworthy_shell_runs_bin_sh() {
    let _env = crate::process_env::lock();
    let _shell = ShellVar::save();
    let _pin = crate::launch_authority::ScopedAuthority::ambient();
    for shell in [None, Some(""), Some("zsh"), Some("./sh")] {
        match shell {
            Some(v) => crate::process_env::set_var("SHELL", v),
            None => crate::process_env::remove_var("SHELL"),
        }
        let (program, args) = host_argv(false);
        assert_eq!(
            (program.as_str(), args[0].as_str()),
            ("/bin/sh", "-c"),
            "{shell:?}"
        );
    }
}

/// #978: the host child keeps the full environment in every posture (only newt's own
/// control plane is removed, exactly the list), so DISPLAY and friends reach it.
#[cfg(not(windows))]
#[test]
fn the_host_child_environment_is_the_inherited_one_minus_the_control_plane() {
    for ambient in [false, true] {
        let _pin = if ambient {
            crate::launch_authority::ScopedAuthority::ambient()
        } else {
            crate::launch_authority::ScopedAuthority::new(true, true)
        };
        let c =
            host_shell_command(super::shell::ShellRoute::BashSh, false, "true", "/tmp").unwrap();
        let mut removed: Vec<String> = c
            .as_std()
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        removed.sort();
        let mut want: Vec<String> = CHILD_STRIPPED_AUTHORITY_ENV
            .iter()
            .map(|k| (*k).to_string())
            .collect();
        want.sort();
        assert_eq!(removed, want, "ambient={ambient}");
        // `get_envs` order is not guaranteed, so compare the SET keys as a set.
        let mut set: Vec<String> = c
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| v.as_ref().map(|_| k.to_string_lossy().into_owned()))
            .collect();
        set.sort();
        // #3755: a tool command has no controlling terminal — ambient or not — so
        // every host-shell child carries the no-op editors. The ambient `--ambient`
        // login shell (#978) runs under the same detached session, so git's `vi`
        // fallback would hang `git rebase --continue` there too; the operator's own
        // editor is therefore not preserved by newt. The child inherits the rest.
        assert_eq!(
            set,
            ["GIT_EDITOR", "GIT_SEQUENCE_EDITOR"]
                .iter()
                .map(|key| key.to_string())
                .collect::<Vec<_>>(),
            "ambient={ambient}"
        );
        for key in [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "DBUS_SESSION_BUS_ADDRESS",
            "XDG_RUNTIME_DIR",
        ] {
            assert!(
                !removed.iter().any(|k| k == key),
                "{key} must reach the child"
            );
        }
    }
}

/// #978 review: a login shell that exists but cannot start (its interpreter is missing) is
/// said out loud in the result, and the call still runs under `/bin/sh` (POSIX, like the
/// guidance the model always gets).
#[cfg(not(windows))]
#[tokio::test]
async fn an_unstartable_login_shell_is_reported_and_falls_back_to_bin_sh() {
    use std::os::unix::fs::PermissionsExt;
    let _env = crate::process_env::lock();
    let _shell = ShellVar::save();
    let dir = tempfile::tempdir().unwrap();
    let zsh = dir.path().join("zsh");
    std::fs::write(&zsh, "#!/no/such/interpreter\n").unwrap();
    std::fs::set_permissions(&zsh, std::fs::Permissions::from_mode(0o755)).unwrap();
    crate::process_env::set_var("SHELL", zsh.to_str().unwrap());
    let _pin = crate::launch_authority::ScopedAuthority::ambient_with_host_bypass();
    let run = super::shell::host_shell_output_with_timeout(
        super::shell::ShellRoute::BashSh,
        "echo hi",
        "/tmp",
        None,
        std::time::Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "hi\n",
        "the call ran under /bin/sh"
    );
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("could not start your login shell"),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

/// #3997: under `--ambient` an interactive bash with no terminal announces itself on
/// stderr. Those two lines were removed from the completed result only, so the expanded
/// Running card showed them while the command ran. The stand-in prints what bash prints.
#[cfg(not(windows))]
#[tokio::test]
async fn the_job_control_notice_is_kept_out_of_live_output_too() {
    use std::os::unix::fs::PermissionsExt;
    let _env = crate::process_env::lock();
    let _shell = ShellVar::save();
    let dir = tempfile::tempdir().unwrap();
    let bash = dir.path().join("bash");
    std::fs::write(
        &bash,
        "#!/bin/sh\n\
         echo 'bash: cannot set terminal process group (-1): Inappropriate ioctl for device' >&2\n\
         echo 'bash: no job control in this shell' >&2\n\
         echo before\n\
         echo 'real diagnostic' >&2\n\
         exit 7\n",
    )
    .unwrap();
    std::fs::set_permissions(&bash, std::fs::Permissions::from_mode(0o755)).unwrap();
    crate::process_env::set_var("SHELL", bash.to_str().unwrap());
    let _pin = crate::launch_authority::ScopedAuthority::ambient();
    let sink = std::sync::Arc::new(RecordingLiveOutput::default());
    let mut session = LiveOutputSession::start(Some(sink.clone())).expect("live session");
    let run = super::shell::host_shell_output_with_timeout(
        super::shell::ShellRoute::BashSh,
        "true",
        "/tmp",
        Some(session.relay()),
        crate::test_guard::HANG_GUARD,
    )
    .await
    .unwrap();
    session.finish();
    let live_stderr: String = sink
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| event.strip_prefix("Stderr:"))
        .collect();
    assert_eq!(live_stderr, "real diagnostic\n", "the live stream");
    assert_eq!(
        String::from_utf8_lossy(&run.stderr),
        "real diagnostic\n",
        "the result"
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "before\n");
    assert_eq!(run.exit_code, 7);
}

/// #978 review: the banner names the interpreter of the route dispatch selects, per route
/// (pure, so every platform runs it).
#[test]
fn the_ambient_interpreter_is_named_from_the_route() {
    use super::shell::{interpreter_for, ShellRoute};
    use crate::ambient_shell::AmbientShell;
    let fallback = AmbientShell::Fallback {
        reason: "$SHELL is not set".into(),
    };
    let login = AmbientShell::Login {
        program: std::path::PathBuf::from("/usr/bin/zsh"),
        args: &["-l", "-i", "-c"],
    };
    let sh = interpreter_for(ShellRoute::BashSh, &fallback);
    assert!(
        sh.contains("/bin/sh -c") && sh.contains("$SHELL is not set"),
        "{sh}"
    );
    assert!(
        interpreter_for(ShellRoute::BashSh, &login).starts_with("your login shell /usr/bin/zsh")
    );
    for route in [ShellRoute::AmbientBrush, ShellRoute::Cmd] {
        let text = interpreter_for(route, &login);
        assert!(
            text.contains("unix-only") && !text.contains("/bin/sh") && !text.contains("zsh"),
            "{text}"
        );
    }
    assert!(interpreter_for(ShellRoute::Cmd, &login).contains("cmd.exe /C"));
    assert!(interpreter_for(ShellRoute::AmbientBrush, &login).contains("Brush"));
    let confined = interpreter_for(ShellRoute::Bridled(crate::ShellEngine::SafeSubset), &login);
    assert!(confined.contains("confined shell"), "{confined}");
}

/// The session's own route, per platform: unix names the login-shell / `/bin/sh` route,
/// Windows names the Brush or cmd shell that actually runs.
#[test]
fn the_banner_interpreter_matches_this_platforms_route() {
    let _pin = crate::launch_authority::ScopedAuthority::ambient_with_host_bypass();
    let fallback = crate::ambient_shell::AmbientShell::Fallback {
        reason: "$SHELL is not set".into(),
    };
    let text = crate::agentic::ambient_interpreter_description(&fallback);
    #[cfg(unix)]
    assert!(
        text.contains("/bin/sh -c") && !text.contains("unix-only"),
        "{text}"
    );
    #[cfg(windows)]
    assert!(
        text.contains("unix-only") && !text.contains("/bin/sh"),
        "Windows must name Brush/cmd, not a unix shell: {text}"
    );
}

/// A denied exec of a path where no program exists is never promptable: the
/// grant could not make it run, and an approval of it was saved to the signed
/// store as `/ws/[/opt/homebrew/bin/python3.13,--version]` in a live session.
/// A bare name is still promptable, since it is resolved at exec time.
#[test]
fn a_denied_path_with_no_program_is_not_promptable() {
    #[cfg(windows)]
    let target = r"C:\ws\[python3.13,--version]";
    #[cfg(not(windows))]
    let target = "/ws/[/opt/homebrew/bin/python3.13,--version]";

    let missing = serde_json::json!({
        "denials": [{"kind": "exec", "target": target, "reason": "r"}]
    });
    assert!(exec_denial_requests_with(&missing, |_| false).is_none());
    assert!(
        exec_denial_requests_with(&missing, |_| true).is_some(),
        "twin: present"
    );
    let bare = serde_json::json!({
        "denials": [{"kind": "exec", "target": "python3", "reason": "r"}]
    });
    assert!(exec_denial_requests_with(&bare, |_| false).is_some());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:08 EST | Date: 2026-12-25
