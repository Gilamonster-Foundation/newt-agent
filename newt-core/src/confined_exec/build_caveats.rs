#[allow(unused_imports)]
use super::*;

/// The directories a build's `PATH` starts from, before any admitted
/// toolchain is put ahead of them ([`bins_first`]): Xcode's own compiler
/// directories on macOS, then the operator's `PATH`.
pub(crate) fn build_base_path() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(target_os = "macos")]
    if let Some(developer) = selected_developer_directory() {
        // Xcode's Developer/usr/bin/cc is another xcrun shim. Prefer its
        // actual compiler, which needs no per-user xcrun cache/frameworks.
        paths.push(PathBuf::from(developer).join("Toolchains/XcodeDefault.xctoolchain/usr/bin"));
        paths.push(PathBuf::from(developer).join("usr/bin"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&path));
    }
    paths
}

/// `bins` ahead of `rest`, with no directory of `rest` repeated: where an
/// admitted toolchain's `bin` goes on a build's `PATH`. One function, so
/// what a build searches and what `newt toolchain check` says a build will
/// find cannot differ. Pure.
pub(crate) fn bins_first(
    bins: impl IntoIterator<Item = PathBuf>,
    rest: impl IntoIterator<Item = PathBuf>,
) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = bins.into_iter().collect();
    for path in rest {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

pub(super) fn operator_tool_home(name: &str, default: &str) -> Option<String> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(default)))
        .filter(|path| path.is_absolute())
        .map(|path| path.to_string_lossy().into_owned())
}

#[cfg(target_os = "macos")]
pub(super) fn selected_macos_sdk() -> Option<String> {
    let developer = Path::new(selected_developer_directory()?);
    [
        "Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk",
        "SDKs/MacOSX.sdk",
    ]
    .into_iter()
    .filter_map(|relative| developer.join(relative).canonicalize().ok())
    .find(|path| path.is_dir() && path.starts_with(developer))
    .map(|path| path.to_string_lossy().into_owned())
}

/// A `Caveats` fence for a repo-configured **build / test / format tool** run on
/// the model's edits (`build_check_cmd`, crew formatters, roadmap `verify`).
///
/// It widens [`workspace_confined_caveats`]'s reads to the **toolchain + package
/// cache** a real build tool needs (so `cargo`/`rustc` resolve and cached deps
/// are found) but NOT `$HOME` broadly — `~/.ssh`, `~/.aws`, `/etc/shadow`, and
/// arbitrary secrets stay unreadable. That closes a read-then-disclose path: a
/// hostile `build_check_cmd = "cat ~/.ssh/id_rsa"` would otherwise surface the
/// key in the tool output the model sees, and the net fence alone (which stops
/// the *child* exfiltrating) does not close the child→output→model channel.
///
/// Writes cover the workspace and its private build scratch partition, never
/// the shared cache or shared temporary parent. The baseline denies networking;
/// build requests narrow the caller's network scope using ordinary spawn policy.
/// Descendants inherit the same filesystem fence.
#[must_use]
pub fn build_tool_caveats(workspace: &Path) -> Caveats {
    build_tool_caveats_with_writes(workspace, &[])
}

/// The build footprint for frame/ceiling checks, including signed declarations.
/// This is not session authority: dispatch must still admit the live roots.
#[must_use]
pub fn configured_build_caveats(workspace: &Path) -> Caveats {
    let mut caveats = build_tool_caveats(workspace);
    if let Scope::Only(reads) = &mut caveats.fs_read {
        reads.extend(crate::toolchains::configured_roots());
    }
    caveats
}

/// [`build_tool_caveats`] plus additional writable roots — for a build tool that
/// legitimately writes OUTSIDE the workspace to an operator-configured location,
/// e.g. crew's shared `CARGO_TARGET_DIR` (one incremental target across the
/// sequential worktrees). Each extra root is an explicit, reviewed grant; `net`
/// stays denied and the read set stays the calibrated toolchain/cache set. Only
/// add roots the OPERATOR configured, not anything the repository controls.
#[must_use]
pub fn build_tool_caveats_with_writes(workspace: &Path, extra_write_roots: &[String]) -> Caveats {
    build_caveats_with_scratch(
        workspace,
        extra_write_roots,
        Some(crate::scratch::build_scratch_base()),
    )
}

pub(super) fn build_caveats_with_scratch(
    workspace: &Path,
    extra_write_roots: &[String],
    scratch_base: Option<PathBuf>,
) -> Caveats {
    build_caveats_with_scratch_root(
        workspace,
        extra_write_roots,
        operator_build_scratch_root(workspace, scratch_base),
    )
}

pub(super) fn build_caveats_with_scratch_root(
    workspace: &Path,
    extra_write_roots: &[String],
    scratch: Option<PathBuf>,
) -> Caveats {
    let scratch = scratch.map(|root| root.to_string_lossy().into_owned());
    let mut write_roots = vec![workspace.to_string_lossy().into_owned()];
    write_roots.extend(extra_write_roots.iter().cloned());
    write_roots.extend(scratch.clone());
    let mut read_roots = build_tool_read_roots(workspace);
    read_roots.extend(scratch);
    Caveats {
        // Calibrated reads: workspace + the toolchain/package-cache roots build
        // tools need — NOT all of `$HOME` (so ~/.ssh etc. stay unreadable). The
        // system dirs (/usr, /lib, loaders) are covered by the sandbox backend's
        // base read paths; here we add the workspace and the per-user caches.
        fs_read: Scope::only(read_roots),
        fs_write: Scope::only(write_roots),
        exec: Scope::All,
        net: Scope::none(),
        max_calls: newt_policy::caveats::CountBound::Unlimited,
        valid_for_generation: Scope::All,
    }
}

/// The read roots a build tool needs beyond the sandbox backend's base system
/// paths: the workspace and per-user toolchain / package caches — resolved
/// from the operator's environment, never
/// `$HOME` as a whole. Deliberately excludes credential dirs (`~/.ssh`, `~/.aws`,
/// `~/.gnupg`): a build tool has no reason to read those, and granting them would
/// reopen the read-then-disclose path.
pub(super) fn build_tool_read_roots(workspace: &Path) -> Vec<String> {
    let mut roots = vec![workspace.to_string_lossy().into_owned()];
    roots.extend(toolchain_read_roots());
    roots
}

/// The per-user toolchain / package-cache roots alone (no workspace), derived
/// from the operator's environment. Shared by [`build_tool_read_roots`] and by
/// [`newt_policy::permissions::widen_caveats`]'s build-tool exec arm — an
/// `exec` grant for `cargo`/`just`/`make` carries the same calibrated reads a
/// lifecycle build gets, one derivation, not two (dec1-build-grant, F35).
///
/// dec1-build-grant round 3 (architect review, PR #2579): every root here is
/// non-secret by construction — narrow this list rather than the callers, and
/// every caller inherits the fix. `$CARGO_HOME` is narrowed to
/// [`cargo_home_read_roots`] (never the whole directory — that grant let
/// `cargo --version; cat $CARGO_HOME/credentials.toml` read the secret
/// straight through it), and `$XDG_CACHE_HOME` is dropped entirely: nothing
/// in this repo has shown a build needs it, and it can hold arbitrary
/// per-tool state (an ML CLI's auth token cache, for one). If a real build
/// ever needs a specific cache subdirectory, grant that subdirectory with a
/// comment naming why — never the whole cache root.
#[must_use]
pub fn toolchain_read_roots() -> Vec<String> {
    let mut roots = Vec::new();
    if let Some(home) = operator_tool_home("CARGO_HOME", ".cargo") {
        roots.extend(cargo_home_read_roots(&home));
    }
    // Cargo's libgit2 opens the system config when loading cached Git repos.
    // Denial is reported as a missing offline checkout (#3289). Grant just
    // this file, as dispatch_caveats_for_git_shell already does.
    #[cfg(unix)]
    roots.push("/etc/gitconfig".to_owned());
    if let Some(path) = operator_tool_home("RUSTUP_HOME", ".rustup") {
        roots.push(path);
    }
    // System C toolchain headers: world-readable OS files with zero
    // disclosure value (P0 U6e) — this is a read-then-disclose fence, and
    // headers carry nothing worth disclosing. macOS is covered by the
    // SDK/Developer roots that `runtime_sandbox_policy` adds instead.
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        roots.push("/usr/include".to_string());
        roots.push("/usr/local/include".to_string());
    }
    // The exact `~/.local/bin` root only — never a wider `~/.local` or
    // `$HOME` grant. `$XDG_BIN_HOME`, if set, overrides it; XDG_BIN_HOME is
    // a proposed, not ratified, XDG variable, so this is deliberately not
    // presented as a standard default.
    if let Some(path) = operator_tool_home("XDG_BIN_HOME", ".local/bin") {
        roots.push(path);
    }
    roots
}

/// `$CARGO_HOME`'s narrow, non-secret read set (dec1-build-grant round 3):
/// `bin/` (cached toolchain binaries), `registry/` (downloaded crate
/// sources), `git/` (vendored git dependencies) — what `cargo build`/`cargo
/// test` reads to resolve dependencies with the network denied — plus the
/// config file, if the operator has one. NEVER `credentials.toml` /
/// `credentials`: those hold registry auth tokens, and the whole-directory
/// grant this replaces handed them to ANY confined command whose leading
/// token merely looked like a build tool. A subdir that doesn't exist yet is
/// a harmless no-op grant, so this never probes the filesystem — same style
/// as the rest of this module's root derivation.
pub(super) fn cargo_home_read_roots(cargo_home: &str) -> Vec<String> {
    let base = Path::new(cargo_home);
    let mut roots: Vec<String> = ["bin", "registry", "git"]
        .into_iter()
        .map(|subdir| base.join(subdir).to_string_lossy().into_owned())
        .collect();
    roots.push(base.join("config.toml").to_string_lossy().into_owned());
    roots.push(base.join("config").to_string_lossy().into_owned());
    roots
}
