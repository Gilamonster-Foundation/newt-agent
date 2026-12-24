use super::*;

/// dec1-build-grant: the build-tool predicate matches a bare name and a
/// pathful target on its file-name component, and rejects an unrelated
/// command — the same convention `DangerTable::is_interpreter` uses.
#[test]
fn is_build_tool_exec_matches_known_names_only() {
    assert!(is_build_tool_exec("cargo"));
    assert!(is_build_tool_exec("just"));
    assert!(is_build_tool_exec("make"));
    assert!(is_build_tool_exec("/usr/bin/cargo"));
    assert!(!is_build_tool_exec("rm"));
    assert!(!is_build_tool_exec("bash"));
}

/// RAII guard that restores an env var to its value at construction on
/// drop, so a failed assertion mid-test does not leak the fake `HOME` (or
/// a cleared `XDG_BIN_HOME`) into every later test in the process.
struct EnvRestore {
    key: &'static str,
    saved: Option<std::ffi::OsString>,
}

impl EnvRestore {
    fn capture(key: &'static str) -> Self {
        Self {
            key,
            saved: std::env::var_os(key),
        }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        crate::process_env::set_or_remove(self.key, self.saved.as_deref().and_then(|v| v.to_str()));
    }
}

/// Regression for the P0 U6e build-lane read fence: the lane could not
/// compile any crate with a C build script (`stdc-predef.h: Permission
/// denied`) or resolve `just` from `~/.local/bin` (`Permission denied`).
///
/// Deterministic (holds `process_env::lock`, pins `HOME` to a fake path,
/// clears `XDG_BIN_HOME` for the default case) rather than reading the
/// ambient environment — a runner with `XDG_BIN_HOME` set or no `HOME`
/// must not flip or skip this assertion.
///
/// The forbidden check reuses [`newt_policy::caveats::permits_path`] — the same
/// containment logic the fence itself enforces — so it is an
/// ancestor-or-equal check, not string equality: a root of `$HOME` itself
/// would pass an equality check against `$HOME/.newt` but must fail this
/// one, since it would still disclose everything under it.
#[test]
fn build_tool_read_roots_include_c_headers_and_local_bin() {
    let _env = crate::process_env::lock();
    let _restore_home = EnvRestore::capture("HOME");
    let _restore_xdg_bin = EnvRestore::capture("XDG_BIN_HOME");
    // Built from temp_dir so it is absolute on every platform: a bare
    // `/fake-…` has no drive prefix on Windows, and operator_tool_home
    // (correctly) drops a non-absolute root.
    let fake_home = std::env::temp_dir().join("fake-home-for-build-tool-read-roots-test");
    let abs_bin_home = std::env::temp_dir()
        .join("abs-bin-home")
        .to_string_lossy()
        .into_owned();
    crate::process_env::set_var("HOME", fake_home.to_str().unwrap());
    crate::process_env::remove_var("XDG_BIN_HOME");

    let roots = build_tool_read_roots(Path::new("/workspace"));
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        assert!(roots.iter().any(|r| r == "/usr/include"));
        assert!(roots.iter().any(|r| r == "/usr/local/include"));
    }
    let local_bin = fake_home.join(".local/bin").to_string_lossy().into_owned();
    assert!(roots.contains(&local_bin));

    // Ancestor-or-equal, not equality: no root may CONTAIN these HOME
    // subtrees (or HOME itself) via the same prefix logic the fs fence
    // enforces in production.
    let read_scope = Scope::only(roots.clone());
    for forbidden in [
        fake_home.clone(),
        fake_home.join(".newt"),
        fake_home.join(".config"),
        fake_home.join(".local/share"),
        fake_home.join(".ssh"),
    ] {
        let forbidden = forbidden.to_string_lossy().into_owned();
        assert!(
            !newt_policy::caveats::permits_path(&read_scope, &forbidden),
            "a build-lane root must not grant read over {forbidden}"
        );
    }

    // An absolute XDG_BIN_HOME override replaces the default.
    crate::process_env::set_var("XDG_BIN_HOME", &abs_bin_home);
    let roots_abs = build_tool_read_roots(Path::new("/workspace"));
    assert!(roots_abs.contains(&abs_bin_home));
    assert!(!roots_abs.contains(&local_bin));

    // A relative XDG_BIN_HOME must be skipped, per operator_tool_home,
    // not silently fall back to the default `~/.local/bin`.
    crate::process_env::set_var("XDG_BIN_HOME", "relative/bin");
    let roots_relative = build_tool_read_roots(Path::new("/workspace"));
    assert!(!roots_relative.iter().any(|r| r == "relative/bin"));
    assert!(!roots_relative.contains(&local_bin));
}

/// dec1-build-grant round 3 (architect review, PR #2579), red test (a):
/// the whole `$CARGO_HOME` directory is no longer a root — a hostile
/// `cargo --version; cat $CARGO_HOME/credentials.toml` read the secret
/// straight through that grant. `toolchain_read_roots` now narrows
/// `$CARGO_HOME` to `bin/`/`registry/`/`git/` + a config file, and drops
/// `$XDG_CACHE_HOME` entirely. Would fail before the fix: `roots`
/// contained the bare `$CARGO_HOME` and `$XDG_CACHE_HOME` strings, which
/// `permits_path` (ancestor-or-equal, the same check the fence itself
/// uses) would have found to cover `credentials.toml` and
/// `huggingface/token`.
#[test]
fn toolchain_read_roots_narrows_cargo_home_and_drops_the_cache_dir() {
    let _env = crate::process_env::lock();
    let _restore_home = EnvRestore::capture("HOME");
    let _restore_cargo = EnvRestore::capture("CARGO_HOME");
    let _restore_xdg_cache = EnvRestore::capture("XDG_CACHE_HOME");
    let fake_home = std::env::temp_dir().join("fake-home-for-toolchain-read-roots-test");
    crate::process_env::set_var("HOME", fake_home.to_str().unwrap());
    crate::process_env::remove_var("CARGO_HOME");
    crate::process_env::remove_var("XDG_CACHE_HOME");

    let roots = toolchain_read_roots();
    let cargo_home = fake_home.join(".cargo");

    // The narrow subdirs a real build needs ARE granted.
    for subdir in ["bin", "registry", "git"] {
        let expected = cargo_home.join(subdir).to_string_lossy().into_owned();
        assert!(roots.contains(&expected), "missing {expected} in {roots:?}");
    }
    for config in ["config.toml", "config"] {
        let expected = cargo_home.join(config).to_string_lossy().into_owned();
        assert!(roots.contains(&expected), "missing {expected} in {roots:?}");
    }
    // The whole CARGO_HOME directory itself is never a root — a
    // directory grant would also cover credentials.toml.
    assert!(!roots
        .iter()
        .any(|r| r == cargo_home.to_string_lossy().as_ref()));

    // The credential files are never covered — ancestor-or-equal check,
    // the same containment logic the fence itself enforces.
    let read_scope = Scope::only(roots.clone());
    // #3289: Cargo opens this file while loading cached Git repositories.
    // Require the exact file; unrelated system files stay excluded.
    #[cfg(unix)]
    {
        assert!(roots.contains(&"/etc/gitconfig".to_owned()));
        assert!(!newt_policy::caveats::permits_path(
            &read_scope,
            "/etc/shadow"
        ));
    }
    for secret in ["credentials.toml", "credentials"] {
        let forbidden = cargo_home.join(secret).to_string_lossy().into_owned();
        assert!(
            !newt_policy::caveats::permits_path(&read_scope, &forbidden),
            "toolchain_read_roots must never grant read over {forbidden}"
        );
    }

    // $XDG_CACHE_HOME is dropped entirely — not a root, and no path
    // beneath the default cache dir is covered either.
    let default_cache = fake_home.join(".cache").to_string_lossy().into_owned();
    assert!(!roots.iter().any(|r| r == &default_cache));
    let hf_token = fake_home
        .join(".cache/huggingface/token")
        .to_string_lossy()
        .into_owned();
    assert!(!newt_policy::caveats::permits_path(&read_scope, &hf_token));
}

#[test]
fn dependency_fetch_is_online_to_crates_io_only_and_never_writes_credentials() {
    let _env = crate::process_env::lock();
    let network = Scope::only(CRATES_IO_FETCH_HOSTS.iter().map(|host| (*host).to_owned()));
    let request = dependency_fetch_request(Path::new("/ws"), Path::new("/ws/sub"), &network);
    assert_eq!(request.origin, ExecOrigin::TrustedInfra);
    assert_eq!(request.net_grant, NetGrant::Unrestricted);
    assert_eq!(request.args, ["fetch", "--locked"]);
    assert_eq!(
        request.caveats.net,
        Scope::only(CRATES_IO_FETCH_HOSTS.iter().map(|host| (*host).to_owned()))
    );
    assert!(request
        .env_grants()
        .iter()
        .all(|(name, _)| name != "CARGO_NET_OFFLINE"));
    if let Some(home) = operator_tool_home("CARGO_HOME", ".cargo") {
        let home = Path::new(&home);
        let registry = home.join("registry").to_string_lossy().into_owned();
        let credentials = home.join("credentials.toml").to_string_lossy().into_owned();
        assert!(newt_policy::caveats::permits_path(
            &request.caveats.fs_write,
            &registry
        ));
        assert!(!newt_policy::caveats::permits_path(
            &request.caveats.fs_write,
            &credentials
        ));
        assert!(!newt_policy::caveats::permits_path(
            &request.caveats.fs_read,
            &credentials
        ));
    }
}

#[test]
fn dependency_fetch_network_grant_does_not_expand_filesystem_authority() {
    let _env = crate::process_env::lock();
    let ws = Path::new("/ws");
    let narrow = Scope::only(CRATES_IO_FETCH_HOSTS.iter().map(|host| (*host).to_owned()));
    let baseline = dependency_fetch_request(ws, ws, &narrow);
    let request = dependency_fetch_request(ws, ws, &Scope::All);
    assert_eq!(request.caveats.net, Scope::All);
    assert_eq!(request.caveats.fs_read, baseline.caveats.fs_read);
    assert_eq!(request.caveats.fs_write, baseline.caveats.fs_write);
    assert_eq!(request.args, baseline.args);
    let denied = dependency_fetch_request(ws, ws, &Scope::none());
    assert_eq!(denied.caveats.net, Scope::none());
}

#[test]
fn build_git_reads_skip_covered_roots() {
    let workspace = Path::new("/ws");
    for (reads, git_dirs, expected) in [
        (
            Scope::only(["/ws".into()]),
            vec!["/ws/.git", "/ws/.git"],
            vec!["/ws"],
        ),
        (
            Scope::only(["/ws".into()]),
            vec!["/repo/.git", "/repo/.git/worktrees/ws"],
            vec!["/repo/.git", "/repo/.git/worktrees/ws", "/ws"],
        ),
        (
            Scope::only(["/repo".into(), "/ws".into()]),
            vec!["/repo/.git", "/repo/.git/worktrees/ws"],
            vec!["/repo", "/ws"],
        ),
        (
            Scope::only(["/ws".into()]),
            vec!["/ws-other/.git"],
            vec!["/ws", "/ws-other/.git"],
        ),
        (Scope::none(), vec!["/repo/.git"], vec!["/repo/.git"]),
        #[cfg(target_os = "macos")]
        (
            Scope::only(["/var/ws".into()]),
            vec!["/private/var/ws/.git"],
            vec!["/var/ws"],
        ),
        #[cfg(windows)]
        (
            Scope::only([r"\\?\C:\ws".into()]),
            vec!["C:/ws/.git"],
            vec![r"\\?\C:\ws"],
        ),
    ] {
        let mut caveats = workspace_confined_caveats(workspace);
        caveats.fs_read = reads;
        let request = ExecRequest::new(
            ExecOrigin::AgentInfluenced,
            "cargo",
            ["check"],
            workspace,
            caveats.clone(),
        )
        .with_build_git_reads_from(
            git_dirs.into_iter().map(str::to_owned).collect(),
            Vec::new(),
        );
        caveats.fs_read = Scope::only(expected.into_iter().map(str::to_owned));
        assert_eq!(
            request.caveats, caveats,
            "only uncovered Git reads are added"
        );
    }
    let request = ExecRequest::new(
        ExecOrigin::AgentInfluenced,
        "cargo",
        ["check"],
        workspace,
        Caveats::top(),
    )
    .with_build_git_reads_from(vec!["/ws/.git".into()], Vec::new());
    assert_eq!(request.caveats, Caveats::top());
}

#[test]
fn build_request_discovers_toolchain_before_replacing_home() {
    let _env = crate::process_env::lock();
    let request = build_tool_request(
        Path::new("/ws"),
        Path::new("/ws"),
        "cargo",
        ["test"],
        &Scope::none(),
    );
    let env: std::collections::BTreeMap<_, _> = request.env_grants().iter().cloned().collect();
    assert_eq!(
        env.get("HOME").map(Path::new),
        Some(request.scratch_dirs[0].as_path())
    );
    assert_eq!(
        env.get("CARGO_TARGET_DIR").map(std::path::Path::new),
        Some(Path::new("/ws").join("target").as_path())
    );
    // `RUSTUP_HOME` env matches an operator override and is fully
    // readable (never a secret; toolchains only).
    if let Some(path) = operator_tool_home("RUSTUP_HOME", ".rustup") {
        assert_eq!(env.get("RUSTUP_HOME"), Some(&path));
        assert!(newt_policy::caveats::permits_path(
            &request.caveats.fs_read,
            &path
        ));
        assert!(!newt_policy::caveats::permits_path(
            &request.caveats.fs_write,
            &path
        ));
    }
    // `CARGO_HOME` env still resolves to the whole home (cargo itself
    // needs that to find its own layout) — but the READ grant is the
    // narrowed `cargo_home_read_roots` set (round 3, PR #2579): the
    // subdirs a build needs are readable, `credentials.toml` is not.
    if let Some(path) = operator_tool_home("CARGO_HOME", ".cargo") {
        assert_eq!(env.get("CARGO_HOME"), Some(&path));
        for subdir in ["bin", "registry", "git"] {
            assert!(newt_policy::caveats::permits_path(
                &request.caveats.fs_read,
                &Path::new(&path).join(subdir).to_string_lossy()
            ));
        }
        assert!(!newt_policy::caveats::permits_path(
            &request.caveats.fs_read,
            &Path::new(&path).join("credentials.toml").to_string_lossy()
        ));
        assert!(!newt_policy::caveats::permits_path(
            &request.caveats.fs_write,
            &path
        ));
    }
    assert!(env.keys().all(|name| [
        "HOME",
        "TMPDIR",
        "TMP",
        "TEMP",
        "PATH",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "CARGO_TARGET_DIR",
        "CARGO_NET_OFFLINE",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "SDKROOT"
    ]
    .contains(&name.as_str())));
    assert_eq!(request.net_grant, NetGrant::DenyAll);
    assert_eq!(request.caveats.exec, Scope::All);
    // Approval is reusable; only the spawn gets the unique run grant.
    let scratch = &request.scratch_dirs[0];
    assert_eq!(
        request.caveats.fs_write,
        build_tool_caveats(Path::new("/ws")).fs_write
    );
    assert_eq!(
        request.spawn_caveats(&request.scratch_dirs).fs_write,
        Scope::only(["/ws".to_owned(), scratch.to_string_lossy().into_owned()])
    );
    assert_eq!(request.scratch_dirs.len(), 1);
    assert_eq!(env.get("TMPDIR").map(Path::new), Some(scratch.as_path()));
    assert!(!scratch.starts_with("/ws"), "{scratch:?}");
    assert!(newt_policy::caveats::permits_path(
        &request.caveats.fs_write,
        &scratch.to_string_lossy()
    ));
    assert!(newt_policy::caveats::permits_path(
        &request.caveats.fs_read,
        &scratch.to_string_lossy()
    ));
}

/// Build and fetch must isolate HOME writes without losing toolchain homes.
#[test]
fn toolchain_requests_keep_home_outside_the_workspace() {
    let _env = crate::process_env::lock();
    let workspace = Path::new("/ws");
    for request in [
        build_tool_request(workspace, workspace, "cargo", ["check"], &Scope::none()),
        dependency_fetch_request(workspace, workspace, &Scope::none()),
    ] {
        let env: std::collections::BTreeMap<_, _> = request.env_grants().iter().cloned().collect();
        let home = Path::new(&env["HOME"]);
        assert!(
            !home.starts_with(workspace),
            "HOME must not pollute the repo"
        );
        assert_eq!(home, request.scratch_dirs[0]);
        if request.private_build_isolation {
            assert!(
                !newt_policy::caveats::permits_path(
                    &request.spawn_caveats(&request.scratch_dirs).fs_write,
                    &home.parent().unwrap().to_string_lossy()
                ),
                "execution grants the run, not its stable approval partition"
            );
        }
        assert_eq!(env["HOME"], env["TMPDIR"]);
        for (name, default) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
            assert_eq!(env.get(name).cloned(), operator_tool_home(name, default));
        }
        assert!(newt_policy::caveats::permits_path(
            &request.caveats.fs_write,
            &home.to_string_lossy()
        ));
        assert!(!newt_policy::caveats::permits_path(
            &request.caveats.fs_write,
            &home.parent().unwrap().parent().unwrap().to_string_lossy()
        ));
    }
}

#[test]
fn each_build_scratch_dir_is_unique() {
    let ws = Path::new("/ws");
    assert_ne!(build_scratch_dir(ws), build_scratch_dir(ws));
}

/// #3639: a session temp dir inside a build partition has a model-writable
/// parent, and the smart harness switches itself off.
#[test]
fn the_session_temp_dir_is_outside_the_build_partition() {
    let session = SessionScratchDir::plan();
    assert!(!session.starts_with(build_scratch_root(Path::new("/ws"))));
}

/// Pure approval/spawn projection; the real pre-push and Brush binaries
/// ground reuse across requests and the resulting kernel fence.
#[test]
fn stable_build_approval_projects_only_acquired_run_scratch() {
    let request = |run: &str| {
        ExecRequest::new(
            ExecOrigin::AgentInfluenced,
            "cargo",
            ["test"],
            "/workspace",
            workspace_confined_caveats(Path::new("/workspace")),
        )
        .scratch_dir(run)
        .with_build_scratch_partition()
    };
    let first = request("/tmp/partition/first");
    let second = request("/tmp/partition/second");
    let approved = first.caveats().clone();
    assert_eq!(first.caveats(), second.caveats());
    for request in [first, second] {
        let owned = [
            request.scratch_dirs[0].clone(),
            PathBuf::from("/tmp/unapproved/run"),
        ];
        let spawn = request.spawn_caveats(&owned);
        let expected = Scope::only([
            "/workspace".to_owned(),
            owned[0].to_string_lossy().into_owned(),
        ]);
        assert_eq!(spawn.fs_read, expected);
        assert_eq!(spawn.fs_write, expected);
        assert_eq!(
            request.caveats(),
            &approved,
            "projection cannot mutate approval"
        );
        assert_eq!(spawn.exec, approved.exec);
        assert_eq!(spawn.net, approved.net);
        assert_eq!(spawn.max_calls, approved.max_calls);
        assert_eq!(spawn.valid_for_generation, approved.valid_for_generation);
        assert_eq!(
            request.spawn_caveats(&[]).fs_write,
            Scope::only(["/workspace".into()]),
            "an unacquired run conveys no scratch write authority"
        );
    }
}

/// Scratch provenance must never swallow an independent input grant, even
/// at the same partition or when metadata is discovered after preparation.
#[test]
fn spawn_scratch_preserves_independent_and_late_input_grants() {
    for input in [
        "/tmp/partition",
        "/tmp/partition/neighbor",
        "/tmp/partition/run/input",
    ] {
        for read in [false, true] {
            let mut caveats = workspace_confined_caveats(Path::new("/workspace"));
            let scope = if read {
                &mut caveats.fs_read
            } else {
                &mut caveats.fs_write
            };
            let Scope::Only(paths) = scope else {
                unreachable!()
            };
            paths.insert(input.into());
            let request = ExecRequest::new(
                ExecOrigin::AgentInfluenced,
                "cargo",
                ["test"],
                "/workspace",
                caveats,
            )
            .scratch_dir("/tmp/partition/run")
            .with_build_scratch_partition();
            let spawn = request.spawn_caveats(&request.scratch_dirs);
            let (inputs, scratch) = if read {
                (spawn.fs_read, spawn.fs_write)
            } else {
                (spawn.fs_write, spawn.fs_read)
            };
            let mut expected = vec!["/workspace".to_owned(), input.to_owned()];
            if input != "/tmp/partition" {
                expected.push("/tmp/partition/run".into());
            }
            assert_eq!(inputs, Scope::only(expected));
            assert_eq!(
                scratch,
                Scope::only(["/workspace".into(), "/tmp/partition/run".into()])
            );
        }
        let request = ExecRequest::new(
            ExecOrigin::AgentInfluenced,
            "cargo",
            ["test"],
            "/workspace",
            workspace_confined_caveats(Path::new("/workspace")),
        )
        .scratch_dir("/tmp/partition/run")
        .with_build_scratch_partition()
        .with_build_git_reads_from(vec![input.into()], Vec::new());
        let spawn = request.spawn_caveats(&request.scratch_dirs);
        let Scope::Only(paths) = spawn.fs_read else {
            unreachable!()
        };
        assert!(
            paths.contains(input),
            "late input must survive narrowing: {input}"
        );
        assert_eq!(
            spawn.fs_write,
            Scope::only(["/workspace".into(), "/tmp/partition/run".into()])
        );
    }
}

#[test]
fn build_network_authority_narrows_hosts_and_preserves_filesystem_fence() {
    let _env = crate::process_env::lock();
    let ws = Path::new("/ws");
    let baseline = build_tool_caveats(ws);
    // #2729: derive the native grant from the effective child scope.
    for (network, expected) in [
        (Scope::none(), Scope::none()),
        (Scope::only(["example.test".into()]), Scope::none()),
        (Scope::All, Scope::All),
    ] {
        let request = build_tool_request(ws, ws, "cargo", ["test"], &network);
        assert_eq!(request.caveats.net, expected);
        assert_eq!(request.caveats.fs_read, baseline.fs_read);
        assert_eq!(request.caveats.fs_write, baseline.fs_write);
        let later = build_tool_request(ws, ws, "cargo", ["test"], &network);
        assert_ne!(request.scratch_dirs, later.scratch_dirs);
        assert_eq!(
            request.caveats(),
            later.caveats(),
            "approval must survive a new run"
        );
        assert_eq!(request.caveats.exec, baseline.exec);
        assert_eq!(request.origin, ExecOrigin::AgentInfluenced);
        assert_eq!(
            request.net_grant,
            if expected == Scope::none() {
                NetGrant::DenyAll
            } else {
                NetGrant::Unrestricted
            }
        );
        assert!(request
            .env_grants()
            .contains(&("CARGO_NET_OFFLINE".into(), "true".into())));
    }
}

#[cfg(unix)]
#[test]
fn scratch_dir_is_owner_only_and_gone_after_the_run() {
    use std::os::unix::fs::PermissionsExt;
    let ws = tempfile::tempdir().unwrap();
    let path = build_scratch_dir(ws.path());
    let guard = ScratchDir::create(&path).unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o700);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    std::fs::write(path.join("cc.tmp"), b"x").unwrap();
    drop(guard);
    assert!(!path.exists(), "scratch dir must be removed");
    assert!(
        !ws.path().join("target").exists(),
        "an empty target/ this run created is removed too"
    );
}

#[cfg(unix)]
#[test]
fn scratch_cleanup_deletes_nothing_else() {
    let ws = tempfile::tempdir().unwrap();
    let target = ws.path().join("target");
    std::fs::create_dir_all(target.join("debug")).unwrap();
    std::fs::write(target.join("debug/keep"), b"k").unwrap();
    let other = ScratchDir::create(&build_scratch_dir(ws.path())).unwrap();
    let path = build_scratch_dir(ws.path());
    drop(ScratchDir::create(&path).unwrap());
    assert!(target.join("debug/keep").is_file());
    assert!(other.path.is_dir(), "a concurrent run's dir is untouched");
    drop(other);
    assert!(target.join("debug/keep").is_file());
}

/// A pre-existing symlink (or anything) at the scratch path is refused,
/// never followed into another place, and its target is left alone.
#[cfg(unix)]
#[test]
fn a_symlink_at_the_scratch_path_is_refused() {
    let ws = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let path = scratch_dir_under(ws.path(), None);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), &path).unwrap();
    assert!(ScratchDir::create(&path).is_err());
    assert!(std::fs::symlink_metadata(&path)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(elsewhere.path().is_dir());
}

/// A missing workspace is a refusal: the scratch guard creates `target/`
/// and below, never the workspace itself or its ancestors.
#[test]
fn a_missing_workspace_is_refused_not_created() {
    let root = tempfile::tempdir().unwrap();
    let ws = root.path().join("missing").join("ws");
    assert!(ScratchDir::create(&scratch_dir_under(&ws, None)).is_err());
    assert!(!root.path().join("missing").exists());
}

/// Pure policy guard for the fetch broker; real rewrite refusal grounds it
/// in the ignored weekly/release tier, including native macOS admission.
#[cfg(feature = "confine")]
#[test]
fn fetch_copy_requires_deny_all_even_with_ambient_session_network() {
    let baseline = Caveats {
        net: Scope::All,
        ..workspace_confined_caveats(Path::new("/ws"))
    };
    let request = ExecRequest::new(
        ExecOrigin::AgentInfluenced,
        "git",
        ["fetch"],
        "/ws",
        baseline.clone(),
    );
    let request = crate::git_staging::confined::fetch_copy_request(request);
    assert_eq!(
        request.net_grant,
        NetGrant::DenyAll,
        "fetch copy lacks a fail-closed network floor"
    );
    assert_eq!(request.caveats.fs_read, baseline.fs_read);
    assert_eq!(request.caveats.fs_write, baseline.fs_write);
    assert_eq!(request.caveats.exec, baseline.exec);
    assert!(request
        .env_grants()
        .iter()
        .any(|(k, v)| k == "GIT_ALLOW_PROTOCOL" && v == "file"));
    for (key, value) in [
        ("core.hooksPath", "/dev/null"),
        ("core.fsmonitor", ""),
        ("protocol.ext.allow", "never"),
    ] {
        let (env_key, _) = request
            .env_grants()
            .iter()
            .find(|(k, v)| k.starts_with("GIT_CONFIG_KEY_") && v == key)
            .unwrap();
        let value_key = env_key.replace("_KEY_", "_VALUE_");
        assert!(request
            .env_grants()
            .iter()
            .any(|(k, v)| k == &value_key && v == value));
    }
}

#[test]
fn request_env_is_exactly_the_grants_nothing_inherited() {
    // #8: the child's environment is the explicit grants only — there is no
    // path by which an ambient credential/switch reaches it.
    let req = ExecRequest::new(
        ExecOrigin::AgentInfluenced,
        "sh",
        ["-c", "true"],
        "/ws",
        workspace_confined_caveats(Path::new("/ws")),
    )
    .env("HOME", "/ws")
    .envs([("LANG".into(), "C".into())]);
    assert_eq!(
        req.env_grants(),
        &[
            ("HOME".to_string(), "/ws".to_string()),
            ("LANG".to_string(), "C".to_string())
        ]
    );
}

#[test]
fn timeout_builder_sets_the_bound_default_is_unbounded() {
    // #1598: the bound is opt-in (unbounded by default so long legitimate
    // builds are not killed), and `.timeout()` records it — the field the
    // real-resource `confined_exec_lifetime` tests exercise for real.
    let base = ExecRequest::new(
        ExecOrigin::AgentInfluenced,
        "sh",
        ["-c", "true"],
        "/ws",
        workspace_confined_caveats(Path::new("/ws")),
    );
    assert_eq!(base.timeout, None);
    assert_eq!(
        base.output_tail, None,
        "and so is what is kept of its output"
    );
    let bounded = base.timeout(Duration::from_secs(5)).keep_output_tail(64);
    assert_eq!(bounded.timeout, Some(Duration::from_secs(5)));
    assert_eq!(bounded.output_tail, Some(64));
}

#[test]
fn build_tool_caveats_calibrated_reads_fenced_writes_no_net() {
    // A build/test tool reads the workspace + toolchain caches, but NOT
    // arbitrary secrets; it must not write outside the workspace fence, and
    // must not reach the network.
    use newt_policy::caveats::ScopeExt;
    let cav = build_tool_caveats(Path::new("/ws"));
    // Reads: the workspace is granted; an arbitrary credential path is not.
    assert!(cav.fs_read.permits(&"/ws".to_string()));
    assert!(
        !cav.fs_read
            .permits(&"/home/someone-else/.ssh/id_rsa".to_string()),
        "a build tool must not be able to READ arbitrary secrets (disclosure via output)"
    );
    assert!(
        matches!(cav.fs_read, Scope::Only(_)),
        "reads are a calibrated set, never open"
    );
    // Writes: workspace only.
    assert!(cav.fs_write.permits(&"/ws".to_string()));
    assert!(
        !cav.fs_write.permits(&"/home/user/.cargo".to_string()),
        "no write to the shared package cache (poisoning) outside the fence"
    );
    assert!(!cav.fs_write.permits(&"/etc".to_string()));
    assert!(
        !cav.fs_write.permits(&"/tmp".to_string()),
        "no write to shared /tmp — only the private workspace scratch partition"
    );
    assert!(
        !cav.net.permits(&"evil.example".to_string()),
        "no network — the exfil channel is closed"
    );
}

/// #2604 escape hatch: an operator build scratch base moves the run out of
/// the repo, to `<base>/<workspace id>/<run>`, and the fence grants exactly
/// that per-workspace root. With no base, nothing is added.
#[test]
fn an_operator_build_scratch_base_moves_the_run_and_is_granted() {
    let ws = Path::new("/ws");
    let base = std::env::temp_dir().join("operator-build-scratch");
    let root = operator_build_scratch_root(ws, Some(base.clone())).unwrap();
    assert_eq!(root.parent(), Some(base.as_path()));
    assert_eq!(
        Some(root.clone()),
        operator_build_scratch_root(ws, Some(base.clone()))
    );
    assert_ne!(
        Some(root.clone()),
        operator_build_scratch_root(Path::new("/other"), Some(base.clone()))
    );

    let run = scratch_dir_under(ws, Some(base.clone()));
    assert_eq!(run.parent(), Some(root.as_path()));
    assert!(
        !run.starts_with(ws),
        "an operator base leaves the workspace"
    );

    let root = root.to_string_lossy().into_owned();
    let cav = build_caveats_with_scratch(ws, &[], Some(base));
    assert!(newt_policy::caveats::permits_path(
        &cav.fs_write,
        &run.to_string_lossy()
    ));
    assert!(newt_policy::caveats::permits_path(&cav.fs_read, &root));

    let default = build_caveats_with_scratch(ws, &[], None);
    assert_eq!(default.fs_write, Scope::only(["/ws".to_owned()]));
    assert!(scratch_dir_under(ws, None).starts_with("/ws/target/tmp"));
}

#[test]
fn build_tool_caveats_with_writes_grants_only_the_named_extra_root() {
    use newt_policy::caveats::ScopeExt;
    let cav = build_tool_caveats_with_writes(Path::new("/ws"), &["/flock/target".to_string()]);
    assert!(cav.fs_write.permits(&"/ws".to_string()));
    assert!(
        cav.fs_write.permits(&"/flock/target".to_string()),
        "the explicitly-granted extra write root is permitted"
    );
    assert!(!cav.fs_write.permits(&"/flock/other".to_string()));
}

#[test]
fn workspace_caveats_fence_reads_writes_to_workspace_and_denies_net() {
    // #9: net is an empty allow-list (deny-all). fs_read/fs_write name only
    // the workspace root; exec stays open (interpreter identity, not behavior).
    use newt_policy::caveats::ScopeExt;
    let cav = workspace_confined_caveats(Path::new("/ws"));
    assert!(cav.fs_write.permits(&"/ws".to_string()));
    assert!(!cav.fs_write.permits(&"/etc".to_string()));
    assert!(cav.fs_read.permits(&"/ws".to_string()));
    assert!(!cav.fs_read.permits(&"/etc/passwd".to_string()));
    // Empty net allow-list permits nothing.
    assert!(!cav.net.permits(&"example.com".to_string()));
    assert!(matches!(cav.net, Scope::Only(ref s) if s.is_empty()));
}

#[test]
fn refusal_displays_are_honest_about_fail_closed() {
    let r = ExecRefused::ConfinementUnenforceable("no Landlock".into());
    assert!(r.to_string().contains("fail-closed"));
}
