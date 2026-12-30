//! Grounds the mocked pre-push contract and refusal tests with the real broker,
//! Git hook, and kernel fence. Run through `--confined-contract --pre-push`.

use super::{
    dispatch, dispatch_with_operator, fixture, real_git, real_git_output, Operator, Scope,
    WorktreeSession,
};
#[cfg(target_os = "linux")]
use newt_core::Caveats;
use std::os::unix::fs::PermissionsExt;

pub(super) async fn run() {
    #[cfg(target_os = "linux")]
    private_mode().await;
    let (_temp, main, _, mut caveats) = fixture();
    real_git(&main, &["checkout", "-qb", "task"]);
    real_git(
        &main,
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    );
    caveats.net = Scope::only(["github.com".to_owned()]);
    let tracking = real_git_output(&main, &["rev-parse", "HEAD"]);
    real_git(
        &main,
        &["commit", "-q", "--allow-empty", "-m", "local change"],
    );
    let oid = real_git_output(&main, &["rev-parse", "HEAD"]);
    let hooks = main.join(".githooks");
    std::fs::create_dir(&hooks).unwrap();
    real_git(&main, &["config", "core.hooksPath", ".githooks"]);
    let hook = hooks.join("pre-push");
    let session = WorktreeSession::default();

    // A successful hook may reach staging, but cannot reach the network: the
    // configured staging parent is a regular file in this isolated fixture.
    let state = main.join("blocked-state");
    std::fs::write(&state, "not a directory").unwrap();
    newt_core::process_env::set_var("NEWT_CONFIG_DIR", state.to_str().unwrap());
    // #3294 grounds the mocked Build admission and pre-push staging contract:
    // a real build tool needs its toolchain read, target and private scratch.
    let tools = tempfile::tempdir().unwrap();
    let bin = tools.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let tool = bin.join("just");
    std::fs::write(
        &tool,
        "#!/bin/sh\nexec /usr/bin/make --no-print-directory\n",
    )
    .unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    newt_core::process_env::set_var("XDG_BIN_HOME", bin.to_str().unwrap());
    std::fs::write(
        main.join("Makefile"),
        concat!(
            "check:\n",
            "\ttest -n \"$$TMPDIR\" && test -d \"$$TMPDIR\"\n",
            "\ttest \"$$CARGO_TARGET_DIR\" = \"$$PWD/target\"\n",
            "\tprintf scratch > \"$$TMPDIR/probe\"\n",
            "\tmkdir -p \"$$CARGO_TARGET_DIR\"\n",
            "\tprintf built > \"$$CARGO_TARGET_DIR/hook-built\"\n",
            "\tprintf '%s' \"$$TMPDIR\" > hook-scratch\n",
        ),
    )
    .unwrap();
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\nexec {}\n",
            newt_mcp_config::mcp::shell_quote_arg(&tool.to_string_lossy())
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut build = newt_core::confined_exec::build_tool_request(
        &main,
        &main,
        "just",
        ["check"],
        &Scope::none(),
    )
    .caveats()
    .clone();
    build.net = caveats.net.clone();
    let out = dispatch(&session, &main, &build, "git push origin task").await;
    assert!(
        out.contains("trusted staging checks failed"),
        "build hook: {out}"
    );
    assert_eq!(
        std::fs::read_to_string(main.join("target/hook-built")).unwrap(),
        "built"
    );
    let scratch = std::fs::read_to_string(main.join("hook-scratch")).unwrap();
    assert!(
        !std::path::Path::new(&scratch).exists(),
        "scratch lease leaked"
    );
    println!("GOVERNED_PRE_PUSH_BUILD_CONFIRMED");

    // Missing or declined Build authority cannot execute even the hook's first tool.
    std::fs::remove_file(main.join("target/hook-built")).unwrap();
    let out = dispatch(&session, &main, &caveats, "git push").await;
    assert!(
        out.contains("requires explicit confined build authority"),
        "{out}"
    );
    assert!(!main.join("target/hook-built").exists());
    for allow in [false, true] {
        let mut operator = Operator::new(allow);
        let out =
            dispatch_with_operator(&session, &main, &caveats, "git push", &mut operator).await;
        assert_eq!(operator.asked[0], main.to_string_lossy());
        assert_eq!(operator.asked.len(), if allow { 2 } else { 1 });
        assert_eq!(main.join("target/hook-built").exists(), allow, "{out}");
        assert!(
            out.contains(if allow {
                "trusted staging checks failed"
            } else {
                "requires explicit confined build authority"
            }),
            "{out}"
        );
    }
    let mut decline = Operator::new(false);
    let out = dispatch_with_operator(
        &session,
        &main,
        &build,
        r#"git push origin task 2>&1 | tail -20; echo "EXIT:${PIPESTATUS[0]}""#,
        &mut decline,
    )
    .await;
    assert!(out.contains("operator did not approve the push"), "{out}");
    assert!(out.contains("EXIT:1"), "{out}");
    assert!(!out.contains("Retry with"), "{out}");
    assert_eq!(decline.asked.len(), 1);
    for expected in ["o/r", "task", &oid] {
        assert!(decline.asked[0].contains(expected), "{:?}", decline.asked);
    }
    decline.asked.clear();
    let out =
        dispatch_with_operator(&session, &main, &build, "git push --dry-run", &mut decline).await;
    assert!(out.contains("trusted staging checks failed"), "{out}");
    assert!(decline.asked.is_empty());
    if let Scope::Only(writes) = &mut caveats.fs_write {
        writes.insert(main.to_string_lossy().into_owned());
        writes.insert(
            newt_core::confined_exec::build_scratch_root(&main)
                .to_string_lossy()
                .into_owned(),
        );
    }
    println!("GOVERNED_PRE_PUSH_BUILD_AUTHORITY_CONFIRMED");

    for tracked in [false, true] {
        if tracked {
            real_git(
                &main,
                &["update-ref", "refs/remotes/origin/task", &tracking],
            );
        }
        std::fs::write(
            &hook,
            "#!/bin/sh\nprintf '%s\\n' \"$1\" \"$2\" > hook-args\ncat > hook-stdin\nprintf 'PRE_PUSH_REJECTED\\n' >&2\nexit 1\n",
        ).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = dispatch(&session, &main, &caveats, "git push origin task").await;
        assert!(out.contains("PRE_PUSH_REJECTED"), "{out}");
        assert!(out.contains("pre-push"), "{out}");
        assert_eq!(
            std::fs::read_to_string(main.join("hook-args")).unwrap(),
            "origin\nhttps://github.com/o/r.git\n"
        );
        let remote = if tracked {
            tracking.clone()
        } else {
            "0".repeat(oid.len())
        };
        assert_eq!(
            std::fs::read_to_string(main.join("hook-stdin")).unwrap(),
            format!("refs/heads/task {oid} refs/heads/task {remote}\n")
        );
    }

    // A deletion feeds the same data as native Git, even with a stale
    // tracking ref. A rejected hook stops before any remote staging.
    let mut operator = Operator::new(true);
    let out = dispatch_with_operator(
        &session,
        &main,
        &caveats,
        "git push origin --delete task",
        &mut operator,
    )
    .await;
    assert!(out.contains("PRE_PUSH_REJECTED"), "{out}");
    assert_eq!(
        std::fs::read_to_string(main.join("hook-stdin")).unwrap(),
        format!("(delete) {} refs/heads/task {oid}\n", "0".repeat(oid.len()))
    );
    assert!(!operator
        .asked
        .iter()
        .any(|q| q.contains("Delete this remote")));

    // A Git branch can contain shell punctuation. It travels only as
    // pre-push data, even when read from HEAD instead of the command.
    let literal = "dev/it's-$(echo>expanded)";
    real_git(&main, &["checkout", "-qb", literal]);
    let out = dispatch(&session, &main, &caveats, "git push origin").await;
    assert!(out.contains("PRE_PUSH_REJECTED"), "{out}");
    assert!(!main.join("expanded").exists());
    assert_eq!(
        std::fs::read_to_string(main.join("hook-stdin")).unwrap(),
        format!(
            "refs/heads/{literal} {oid} refs/heads/{literal} {}\n",
            "0".repeat(oid.len())
        )
    );
    real_git(&main, &["checkout", "-q", "task"]);

    std::fs::write(&hook, "#!/bin/sh\nprintf accepted > hook-accepted\n").unwrap();
    let out = dispatch(&session, &main, &caveats, "git push --dry-run").await;
    assert_eq!(
        std::fs::read_to_string(main.join("hook-accepted")).unwrap(),
        "accepted"
    );
    assert!(!out.contains("pre-push hook refused"), "{out}");
    assert!(out.contains("trusted staging checks failed"), "{out}");

    // #3389: the broker's own `-c core.hooksPath` must not reach the
    // repository hook's descendants. Grounds the helper's environment: a hook
    // that commits in a scratch repository sees the Git configuration a plain
    // `git push` would give it, so no injected hooks path and no broker config.
    std::fs::write(
        &hook,
        concat!(
            "#!/bin/sh\nset -e\nroot=$PWD\nrm -rf scratch-3389\nmkdir scratch-3389\n",
            "printf '%s' \"${GIT_CONFIG_PARAMETERS-unset}\" > hook-config-env\n",
            "cd scratch-3389\ngit init -q\nprintf x > f\ngit add f\n",
            "git -c user.name=n -c user.email=n@example.com -c commit.gpgsign=false commit -q -m scratch\n",
            "(git config --show-origin --get core.hooksPath || echo none) > \"$root/hook-hookspath\"\n",
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = dispatch(&session, &main, &caveats, "git push origin task").await;
    assert!(
        !out.contains("pre-push hook refused"),
        "scratch commit: {out}"
    );
    assert!(out.contains("trusted staging checks failed"), "{out}");
    assert_eq!(
        std::fs::read_to_string(main.join("hook-hookspath"))
            .unwrap()
            .trim(),
        "none",
        "injected hooks path leaked to the hook's descendants"
    );
    let leaked = std::fs::read_to_string(main.join("hook-config-env")).unwrap();
    assert!(!leaked.contains("core.hooksPath"), "{leaked}");
    println!("GOVERNED_PRE_PUSH_CONFIG_ENV_CONFIRMED");

    // Native Git skips absent and non-executable hooks. Both paths still
    // require the confined broker and then reach the blocked staging parent.
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::remove_file(main.join("hook-accepted")).unwrap();
    let out = dispatch(&session, &main, &caveats, "git push").await;
    assert!(out.contains("trusted staging checks failed"), "{out}");
    assert!(!main.join("hook-accepted").exists());
    std::fs::remove_file(&hook).unwrap();
    let out = dispatch(&session, &main, &caveats, "git push").await;
    assert!(out.contains("trusted staging checks failed"), "{out}");

    // A configured hook hidden by the Build fence is not an absent hook.
    // Silently ignoring it would publish a commit without its required checks.
    let forbidden = tempfile::tempdir().unwrap();
    let hidden = forbidden.path().join("pre-push");
    // An executable hook that exits successfully makes both accidentally
    // running it and silently skipping it observable as a staging attempt.
    std::fs::write(&hidden, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o755)).unwrap();
    real_git(
        &main,
        &[
            "config",
            "core.hooksPath",
            forbidden.path().to_str().unwrap(),
        ],
    );
    let out = dispatch(&session, &main, &caveats, "git push").await;
    assert!(
        out.contains("no push was staged"),
        "inaccessible hook: {out}"
    );
    real_git(&main, &["config", "core.hooksPath", ".githooks"]);

    // No host fallback when the hook attempts a write outside its grant.
    let marker = forbidden.path().join("escaped");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\nprintf escaped > {}\n",
            newt_mcp_config::mcp::shell_quote_arg(&marker.to_string_lossy())
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = dispatch(&session, &main, &caveats, "git push").await;
    assert!(out.contains("pre-push"), "{out}");
    assert!(!marker.exists(), "hook escaped its filesystem fence");

    // Even an ambient network grant for publication stays unavailable to hook code.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    std::fs::write(main.join("network-probe.py"), format!(
        "import socket\ntry:\n    socket.create_connection(('127.0.0.1', {}), timeout=1)\nexcept PermissionError:\n    pass\nelse:\n    raise AssertionError('hook acquired network')\n", listener.local_addr().unwrap().port()
    )).unwrap();
    std::fs::write(&hook, "#!/bin/sh\nexec python3 network-probe.py\n").unwrap();
    let mut network = caveats.clone();
    network.net = Scope::All;
    let out = dispatch(&session, &main, &network, "git push").await;
    assert!(
        out.contains("trusted staging checks failed"),
        "network fence: {out}"
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    // Seatbelt's documented build policy denies even binding a loopback socket.
    // Ground that policy independently of Linux's private namespace case.
    #[cfg(target_os = "macos")]
    {
        std::fs::write(
            main.join("network-probe.py"),
            concat!(
                "import socket\n",
                "with socket.socket() as listener:\n",
                "    try: listener.bind(('127.0.0.1', 0))\n",
                "    except PermissionError: pass\n",
                "    else: raise AssertionError('hook acquired a loopback listener')\n",
            ),
        )
        .unwrap();
        let out = dispatch(&session, &main, &network, "git push").await;
        assert!(
            out.contains("trusted staging checks failed"),
            "Seatbelt bind: {out}"
        );
    }
    println!("GOVERNED_PRE_PUSH_NETWORK_DENIED_CONFIRMED");

    // A linked worktree's default hooks live in the common repository, while
    // the hook runs in that worktree's root even when invoked in a subdirectory.
    real_git(&main, &["config", "--unset", "core.hooksPath"]);
    let common_hooks = main.join(".git/hooks");
    std::fs::create_dir_all(&common_hooks).unwrap();
    let common_hook = common_hooks.join("pre-push");
    std::fs::write(
        &common_hook,
        "#!/bin/sh\nprintf linked > linked-hook\nprintf 'LINKED_HOOK_REJECTED\\n' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&common_hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let linked = main.parent().unwrap().join("linked");
    real_git(
        &main,
        &["worktree", "add", "-qb", "linked", linked.to_str().unwrap()],
    );
    if let Scope::Only(writes) = &mut caveats.fs_write {
        writes.insert(linked.to_string_lossy().into_owned());
        writes.insert(
            newt_core::confined_exec::build_scratch_root(&linked)
                .to_string_lossy()
                .into_owned(),
        );
    }
    // Grounds the build-read contract when a parent session targets an existing
    // linked checkout. The session can plan the push, but its hook's build fence
    // cannot read the sibling's metadata until session bootstrap binds it.
    let refused = dispatch(&session, &linked, &caveats, "git push --dry-run").await;
    assert!(
        refused.contains("start Newt in the linked worktree"),
        "{refused}"
    );
    assert!(!linked.join("linked-hook").exists());
    newt_core::git_hardening::own_gitdir_grants(&linked);
    let sub = linked.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let out = dispatch(&session, &sub, &caveats, "git push").await;
    assert!(out.contains("LINKED_HOOK_REJECTED"), "{out}");
    assert_eq!(
        std::fs::read_to_string(linked.join("linked-hook")).unwrap(),
        "linked"
    );

    // The common Git directory is readable to the hook, but cannot be mutated.
    let config = main.join(".git/config");
    let original = std::fs::read(&config).unwrap();
    std::fs::write(
        &common_hook,
        format!(
            "#!/bin/sh\nprintf poisoned > {}\n",
            newt_mcp_config::mcp::shell_quote_arg(&config.to_string_lossy())
        ),
    )
    .unwrap();
    let out = dispatch(&session, &sub, &caveats, "git push").await;
    assert!(out.contains("pre-push hook refused"), "{out}");
    assert_eq!(std::fs::read(&config).unwrap(), original);
    println!("GOVERNED_PRE_PUSH_GIT_PROTECTION_CONFIRMED");

    // An explicit per-call hang guard still owns the broker and hook descendants.
    std::fs::write(&common_hook, "#!/bin/sh\nexec sleep 30\n").unwrap();
    let out = newt_core::execute_tool(
        "run_command",
        &serde_json::json!({"command": "git push", "timeout_secs": 1}),
        &main.to_string_lossy(),
        false,
        200,
        &caveats,
        &mut newt_core::NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;
    assert!(out.contains("pre-push hook refused"), "{out}");
    assert!(out.contains("deadline expired"), "{out}");
    println!("GOVERNED_PRE_PUSH_CONTRACT_CONFIRMED");
}

/// #3372: a hook that needs private build mode (loopback sockets) must run in
/// it through the governed push, with the operator's toolchains admitted.
/// Grounds the mocked pre-push admission: the unit tier asserts the request is
/// a private build, never which mode the real fence then selects. The
/// workspace lives beneath cargo's test scratch directory, not under a covered
/// temporary mount, which would deliberately fall back.
#[cfg(target_os = "linux")]
async fn private_mode() {
    const LOOPBACK: &str = "import socket\nlisten = socket.socket()\nlisten.bind(('127.0.0.1', 0))\nlisten.listen(1)\nsocket.create_connection(listen.getsockname(), timeout=2).close()\nlisten.accept()[0].close()\n";
    let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let main = temp.path().canonicalize().unwrap().join("main");
    std::fs::create_dir(&main).unwrap();
    // The scenario's own HOME and PATH sit under /tmp, which would itself
    // select the fallback. Use a home beside the workspace, restore on exit.
    let home = temp.path().canonicalize().unwrap().join("home");
    std::fs::create_dir(&home).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let saved = [
        "HOME",
        "PATH",
        "NEWT_EXEC_PATHS",
        "NEWT_EVENT_JOURNAL",
        "XDG_RUNTIME_DIR",
    ]
    .map(|key| (key, std::env::var_os(key)));
    // The broker's hook-symlink directory must also sit outside /tmp.
    let runtime = temp.path().canonicalize().unwrap().join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    newt_core::process_env::set_var("XDG_RUNTIME_DIR", runtime.to_str().unwrap());
    newt_core::process_env::set_var("HOME", home.to_str().unwrap());
    newt_core::process_env::set_var("PATH", "/usr/bin:/bin");
    newt_core::process_env::set_var("NEWT_EXEC_PATHS", "/usr/bin:/bin");
    newt_core::process_env::set_var(
        "NEWT_EVENT_JOURNAL",
        home.join("events.jsonl").to_str().unwrap(),
    );
    real_git(&main, &["init", "-q", "-b", "main"]);
    real_git(&main, &["commit", "-q", "--allow-empty", "-m", "seed"]);
    real_git(&main, &["checkout", "-qb", "task"]);
    real_git(
        &main,
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    );
    real_git(&main, &["commit", "-q", "--allow-empty", "-m", "change"]);
    let state = main.join("blocked-state");
    std::fs::write(&state, "not a directory").unwrap();
    newt_core::process_env::set_var("NEWT_CONFIG_DIR", state.to_str().unwrap());
    std::fs::write(main.join("loopback.py"), LOOPBACK).unwrap();
    let hooks = main.join(".githooks");
    std::fs::create_dir(&hooks).unwrap();
    real_git(&main, &["config", "core.hooksPath", ".githooks"]);
    let hook = hooks.join("pre-push");
    let caveats = Caveats {
        fs_write: Scope::only([
            main.to_string_lossy().into_owned(),
            newt_core::confined_exec::build_scratch_root(&main)
                .to_string_lossy()
                .into_owned(),
        ]),
        net: Scope::only(["github.com".to_owned()]),
        ..Caveats::top()
    };
    let session = WorktreeSession::default();
    let mut operator = Operator::new(true);
    // Without `--require-build-netns` a host that cannot make the namespaces
    // (an unprivileged-userns restriction) passes this case on the fallback.
    let require = std::env::args().any(|arg| arg == "--require-build-netns");
    let push = |hook_exit: i32| {
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\nprintf ran > hook-ran\npython3 loopback.py || exit 2\nprintf private > hook-private\nexit {hook_exit}\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        for marker in ["hook-ran", "hook-private"] {
            let _ = std::fs::remove_file(main.join(marker));
        }
    };
    for passes in [true, false] {
        push(i32::from(!passes));
        let out = dispatch_with_operator(
            &session,
            &main,
            &caveats,
            "git push origin task",
            &mut operator,
        )
        .await;
        if !require && out.contains("deny-all fallback") {
            println!("private build namespaces unavailable on this host: fallback accepted");
            break;
        }
        assert_eq!(
            std::fs::read_to_string(main.join("hook-private")).unwrap_or_default(),
            "private",
            "hook needing loopback did not pass: {out}"
        );
        if passes {
            assert!(!out.contains("pre-push hook refused"), "{out}");
        } else {
            assert!(
                out.contains("Build isolation: private loopback only"),
                "{out}"
            );
            assert!(!out.contains("deny-all fallback"), "{out}");
        }
    }
    // Residual: with no runtime or cache directory outside /tmp the helper
    // directory stays there, so the run falls back and says so; a hook that
    // does not need private mode still runs.
    newt_core::process_env::remove_var("XDG_RUNTIME_DIR");
    std::fs::write(&hook, "#!/bin/sh\nprintf ran > hook-ran\nexit 1\n").unwrap();
    let _ = std::fs::remove_file(main.join("hook-ran"));
    let out = dispatch_with_operator(
        &session,
        &main,
        &caveats,
        "git push origin task",
        &mut operator,
    )
    .await;
    assert_eq!(std::fs::read(main.join("hook-ran")).unwrap(), b"ran");
    assert!(out.contains("deny-all fallback"), "{out}");
    for (key, value) in saved {
        match value {
            Some(value) => newt_core::process_env::set_var(key, value.to_str().unwrap()),
            None => newt_core::process_env::remove_var(key),
        }
    }
    println!("GOVERNED_PRE_PUSH_PRIVATE_MODE_CONFIRMED");
}
