#[allow(unused_imports)]
use super::*;

/// The Xcode binaries a bare-name exec grant already reaches: for each granted
/// name whose `/usr/bin/<name>` is present, `<developer>/usr/bin/<name>`.
///
/// On macOS `/usr/bin/python3`, `/usr/bin/git`, `/usr/bin/clang` and the rest
/// are xcrun shims that only forward to that binary, and the shell lane puts
/// `<developer>/usr/bin` first on the child's PATH so the shim's per-user xcrun
/// cache is never needed. A bare grant resolves only against the system dirs,
/// though, so without the twin the kernel refused the very binary PATH chose
/// (`execvp() of 'python3' failed: Operation not permitted`). Admitting it is
/// the grant the operator already made, as agent-bridle admits `/bin/bash` for
/// a granted `/bin/sh`. Empty off macOS or with no selected developer dir.
#[must_use]
pub(crate) fn developer_exec_twins<'a>(exec: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    #[cfg(target_os = "macos")]
    if let Some(developer) = selected_developer_directory() {
        return exec
            .into_iter()
            .filter(|name| !name.contains('/') && Path::new("/usr/bin").join(name).is_file())
            .map(|name| Path::new(developer).join("usr/bin").join(name))
            .filter_map(|twin| twin.canonicalize().ok())
            .filter(|twin| twin.is_file())
            .flat_map(|twin| {
                let companions = launcher_companions(&twin, |path| path.is_file());
                std::iter::once(twin).chain(companions)
            })
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
    }
    let _ = exec;
    Vec::new()
}

/// What a macOS framework launcher (`<Name>.framework/Versions/<v>/bin/<tool>`)
/// re-spawns, relative to its `Versions/<v>` directory. Python's framework build
/// runs its interpreter from an app bundle so it gets a bundle identity.
#[cfg(any(all(test, unix), target_os = "macos"))]
const FRAMEWORK_LAUNCHER_COMPANIONS: &[&str] = &["Resources/Python.app/Contents/MacOS/Python"];

/// The companions a framework launcher at `real` (already canonical) re-spawns:
/// a `Versions/<v>/bin/<tool>` launches its bundle's binary, which the kernel
/// fence must admit too, or the granted launcher dies in `posix_spawn`.
/// `is_file` is the filesystem, given so the rule is testable without one.
#[cfg(any(all(test, unix), target_os = "macos"))]
fn launcher_companions(real: &Path, is_file: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    real.parent()
        .and_then(Path::parent)
        .map(|version| {
            FRAMEWORK_LAUNCHER_COMPANIONS
                .iter()
                .map(|relative| version.join(relative))
                .filter(|companion| is_file(companion))
                .collect()
        })
        .unwrap_or_default()
}

/// [`launcher_companions`] of every ABSOLUTE exec grant, through its symlinks.
///
/// A venv's `bin/python` (every `--venv` grant is absolute) links to a Homebrew
/// or python.org framework launcher. agent-bridle admits the resolved launcher,
/// but the launcher re-spawns `Python.app/Contents/MacOS/Python`, which nothing
/// admitted, so the venv's interpreter failed with `posix_spawn: …/Python:
/// Undefined error: 0` while the grant said yes. Bare names are left to
/// [`developer_exec_twins`]; relative grants are not resolved, because they
/// resolve against the model-writable working directory.
#[cfg(any(all(test, unix), all(feature = "confine", target_os = "macos")))]
fn absolute_grant_companions<'a>(
    exec: impl IntoIterator<Item = &'a String>,
    canonicalize: impl Fn(&Path) -> std::io::Result<PathBuf>,
    is_file: impl Fn(&Path) -> bool,
) -> Vec<String> {
    exec.into_iter()
        .map(Path::new)
        .filter(|grant| grant.is_absolute())
        .filter_map(|grant| canonicalize(grant).ok())
        .flat_map(|real| launcher_companions(&real, &is_file))
        .map(|companion| companion.to_string_lossy().into_owned())
        .collect()
}

/// The binaries the granted absolute execs re-spawn on this host. Empty off
/// macOS: only a macOS framework launcher re-spawns a bundle binary.
#[cfg(any(test, feature = "confine"))]
#[must_use]
pub(crate) fn exec_grant_companions<'a>(exec: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    #[cfg(target_os = "macos")]
    return absolute_grant_companions(exec, Path::canonicalize, Path::is_file);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = exec;
        Vec::new()
    }
}

/// The system's selected toolchain, resolved once without repository env/cwd.
#[cfg(target_os = "macos")]
pub(crate) fn selected_developer_directory() -> Option<&'static str> {
    static DEVELOPER: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    DEVELOPER
        .get_or_init(|| {
            let output = std::process::Command::new("/usr/bin/xcode-select")
                .arg("-p")
                .env_clear()
                .current_dir("/")
                .stdin(std::process::Stdio::null())
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let path = std::path::PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
            if !path.is_absolute() || !path.is_dir() {
                return None;
            }
            path.canonicalize().ok()?.to_str().map(str::to_owned)
        })
        .as_deref()
}

/// The selected toolchain's tool directory, where the real developer tools live
/// that Apple's locator stubs (`/usr/bin/git`, `python3`, ...) only forward to.
/// Derived from [`selected_developer_directory`]: the host's own `xcode-select`
/// answer, never a fixed path and never read from the confined child (#3156).
#[cfg(target_os = "macos")]
pub(crate) fn developer_tool_directory() -> Option<PathBuf> {
    selected_developer_directory().map(|developer| Path::new(developer).join("usr/bin"))
}

/// A `Caveats` fence for an attacker-influenced subprocess confined to
/// `workspace`: it may read and write **only** beneath the workspace root, run
/// any program (an interpreter's *identity* is admitted; its behavior is bounded
/// by the fs/net axes — see `agent_bridle::AxisEnforcement::Kernel`'s doc), and reach **no**
/// network (empty `net` → kernel deny-all). Built axis-by-axis so a headless
/// dispatch path never even mentions `Caveats::top()` (the `#94` no-top-leak
/// guard).
#[must_use]
pub fn workspace_confined_caveats(workspace: &Path) -> Caveats {
    let root = workspace.to_string_lossy().into_owned();
    Caveats {
        fs_read: Scope::only([root.clone()]),
        fs_write: Scope::only([root]),
        exec: Scope::All,
        // Empty net allow-list → a kernel deny-all under Landlock ABI-v4 /
        // Seatbelt. Untrusted code has no network without an explicit grant (#9).
        net: Scope::none(),
        max_calls: newt_policy::caveats::CountBound::Unlimited,
        valid_for_generation: Scope::All,
    }
}

/// Fill the operator's Cargo package cache with the crates `Cargo.lock` pins, so
/// the offline build lane ([`build_tool_request`]) can resolve them.
///
/// `cargo fetch --locked` compiles nothing and runs no build script, and
/// `--locked` binds every download to the lockfile's checksums. The argv is
/// fixed here, never model-supplied, so it runs as [`ExecOrigin::TrustedInfra`]:
/// host restrictions remain subject to Bridle's platform admission checks.
/// The fetch path is registered as `dependency-fetch-egress` in
/// `docs/security/ocap-deviations.md`; callers must hold the operator's `net`
/// grant for [`CRATES_IO_FETCH_HOSTS`] before running this. `network` carries
/// that authority (including an explicit unrestricted grant); this builder
/// never grants a host the caller did not provide.
#[must_use]
pub fn dependency_fetch_request(
    workspace: &Path,
    cwd: &Path,
    network: &Scope<String>,
) -> ExecRequest {
    let writes: Vec<String> = operator_tool_home("CARGO_HOME", ".cargo")
        .map(|home| cargo_home_fetch_write_roots(&home))
        .unwrap_or_default();
    toolchain_request(
        ExecOrigin::TrustedInfra,
        workspace,
        cwd,
        "cargo",
        ["fetch", "--locked"],
        |_| {
            let mut caveats = build_tool_caveats_with_writes(workspace, &writes);
            caveats.net = network.clone();
            caveats
        },
    )
}

/// What a fetch writes under `$CARGO_HOME`: the registry (index cache, `.crate`
/// files, extracted sources) and cargo's package-cache lock files. Not the
/// whole directory, which holds `credentials.toml`.
pub(super) fn cargo_home_fetch_write_roots(cargo_home: &str) -> Vec<String> {
    let base = Path::new(cargo_home);
    [
        "registry",
        ".package-cache",
        ".package-cache-mutate",
        ".global-cache",
        ".global-cache-journal",
        ".global-cache-wal",
        ".global-cache-shm",
    ]
    .into_iter()
    .map(|entry| base.join(entry).to_string_lossy().into_owned())
    .collect()
}

/// The environment every toolchain child shares: an env-empty start, a private
/// scratch HOME, a workspace target, operator tool homes, and a PATH that finds
/// the real compiler. HOME and temporary files share the admitted run lease;
/// developer-tool caches and Linux dot directories cannot dirty the checkout.
/// Network policy is the caller's.
pub(super) fn toolchain_request(
    origin: ExecOrigin,
    workspace: &Path,
    cwd: &Path,
    program: impl Into<String>,
    args: impl IntoIterator<Item = impl Into<String>>,
    caveats: impl FnOnce(&Path) -> Caveats,
) -> ExecRequest {
    let scratch = build_scratch_dir(workspace);
    // Let the Build caller grant this exact run without rediscovering or
    // removing explicit workspace, toolchain and extra-write roots.
    let caveats = caveats(&scratch);
    let mut request = ExecRequest::new(origin, program, args, cwd, caveats)
        .env("HOME", scratch.to_string_lossy())
        .env("TMPDIR", scratch.to_string_lossy())
        .env("TMP", scratch.to_string_lossy())
        .env("TEMP", scratch.to_string_lossy())
        .scratch_dir(scratch)
        .env(
            "CARGO_TARGET_DIR",
            workspace.join("target").to_string_lossy(),
        )
        // Operator Cargo config may name an out-of-fence compiler cache daemon.
        // A confined build uses the compiler directly, not that ambient deputy.
        .env("RUSTC_WRAPPER", "")
        .env("RUSTC_WORKSPACE_WRAPPER", "");
    for (name, default) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
        if let Some(path) = operator_tool_home(name, default) {
            request = request.env(name, path);
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(sdk) = selected_macos_sdk() {
        request = request.env("SDKROOT", sdk);
    }
    if let Ok(path) = std::env::join_paths(build_base_path()) {
        request = request.env("PATH", path.to_string_lossy());
    }
    request.with_build_git_reads(workspace)
}

// The fixtures use macOS absolute paths, which require Unix path semantics.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const VENV_PYTHON: &str = "/ws/.venv/bin/python";
    const LAUNCHER: &str =
        "/opt/homebrew/Cellar/python@3.15/3.15.2/Frameworks/Python.framework/Versions/3.15/bin/python3.15";
    const COMPANION: &str = "/opt/homebrew/Cellar/python@3.15/3.15.2/Frameworks/Python.framework/Versions/3.15/Resources/Python.app/Contents/MacOS/Python";

    /// The live failure: a `--venv` grant of `.venv/bin/python` links to
    /// Homebrew's framework launcher, which re-spawns its bundle binary.
    fn host(path: &Path) -> std::io::Result<PathBuf> {
        match path.to_str() {
            Some(VENV_PYTHON) => Ok(PathBuf::from(LAUNCHER)),
            Some(other) if other.starts_with('/') => Ok(PathBuf::from(other)),
            _ => Err(std::io::ErrorKind::NotFound.into()),
        }
    }

    #[test]
    fn a_venv_grant_admits_the_framework_launchers_companion() {
        let grants = [VENV_PYTHON.to_string()];
        let companions = absolute_grant_companions(&grants, host, |p| p == Path::new(COMPANION));
        assert_eq!(companions, [COMPANION]);
    }

    /// Twins: a plain (non-framework) interpreter has no bundle companion on
    /// disk; a bare name is `developer_exec_twins`' job; a relative grant would
    /// resolve against the model-writable cwd; an unresolvable grant admits
    /// nothing. Each gains no companion even when every path "is a file".
    #[test]
    fn only_a_resolved_absolute_framework_launcher_gains_a_companion() {
        let grants = [VENV_PYTHON.to_string()];
        assert!(absolute_grant_companions(&grants, host, |_| false).is_empty());
        let unresolvable = |p: &Path| {
            if p == Path::new("/missing/python") {
                Err(std::io::ErrorKind::NotFound.into())
            } else {
                host(p)
            }
        };
        for grant in ["python3", ".venv/bin/python", "/missing/python"] {
            let grants = [grant.to_string()];
            assert!(
                absolute_grant_companions(&grants, unresolvable, |_| true).is_empty(),
                "{grant}"
            );
        }
    }
}
