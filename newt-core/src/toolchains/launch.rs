//! Which programs the confined build lane cannot launch, and why (#3371).
//!
//! A build runs with its reads fenced to the workspace, a calibrated set of
//! toolchain and system roots, and the operator-signed toolchain roots. A
//! program outside all of them is still named by `PATH`, so the build reaches
//! for it and the launch fails with `Permission denied`, which reads as a
//! broken build. This module answers the question first, from the same read
//! set the lane installs, without spawning anything.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Why the build lane cannot launch a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchDenial {
    /// No absolute `PATH` entry holds an executable of that name.
    NotFound,
    /// The program exists, outside every root a build may read.
    OutsideReadSet,
}

impl LaunchDenial {
    #[must_use]
    pub fn explain(self) -> &'static str {
        match self {
            Self::NotFound => "not on PATH",
            Self::OutsideReadSet => "outside the roots a build may read",
        }
    }
}

/// A program a build needs and the lane cannot launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unlaunchable {
    pub name: String,
    /// Where `PATH` finds it, with symlinks resolved. `None` when not found.
    pub path: Option<PathBuf>,
    pub denial: LaunchDenial,
}

/// `None` when a build may launch `program`: it resolved, and it lies under
/// one of `readable`. Pure.
#[must_use]
pub fn launch_denial(program: Option<&Path>, readable: &[PathBuf]) -> Option<LaunchDenial> {
    match program {
        None => Some(LaunchDenial::NotFound),
        Some(path) if readable.iter().any(|root| path.starts_with(root)) => None,
        Some(_) => Some(LaunchDenial::OutsideReadSet),
    }
}

/// Of `names`, the ones a build cannot launch. `resolve` maps a name to its
/// real path, or `None` when `PATH` does not hold it. Pure.
#[must_use]
pub fn unlaunchable_with(
    names: &[String],
    readable: &[PathBuf],
    resolve: impl Fn(&str) -> Option<PathBuf>,
) -> Vec<Unlaunchable> {
    names
        .iter()
        .filter_map(|name| {
            let path = resolve(name);
            launch_denial(path.as_deref(), readable).map(|denial| Unlaunchable {
                name: name.clone(),
                path,
                denial,
            })
        })
        .collect()
}

/// The roots a confined build may read on this host, apart from its own
/// workspace: the lane's calibrated toolchain roots, the sandbox's system and
/// executable roots, and the operator-signed toolchain roots.
#[cfg(feature = "confine")]
#[must_use]
pub fn build_read_roots() -> Vec<PathBuf> {
    let policy = crate::confined_exec::runtime_sandbox_policy();
    crate::confined_exec::toolchain_read_roots()
        .into_iter()
        .chain(policy.base_read_paths.resolve())
        .chain(policy.bin_read_paths.resolve())
        .chain(super::configured_roots())
        .map(PathBuf::from)
        .collect()
}

/// The directories a build searches for a program, in order: each signed
/// toolchain root's `bin`, then `base`, the lane's own starting path. Not
/// the operator's `PATH`: there an admitted program is still found where the
/// operator's shell finds it, outside what a build may read, and would be
/// offered for admission a second time. Pure.
#[must_use]
pub fn build_search_path(
    signed_roots: impl IntoIterator<Item = impl AsRef<Path>>,
    base: Vec<PathBuf>,
) -> Vec<PathBuf> {
    crate::confined_exec::bins_first(
        signed_roots
            .into_iter()
            .map(|root| root.as_ref().join("bin")),
        base,
    )
}

/// Where `PATH` finds `name`, with symlinks resolved: the file a launch would
/// actually open.
#[must_use]
pub fn resolve_on_path(path: Option<&OsStr>, name: &str) -> Option<PathBuf> {
    crate::git_hardening::resolve_trusted_program(Path::new("."), path, name)
        .ok()
        .and_then(|found| std::fs::canonicalize(found).ok())
}

/// The programs a build of `repo_dir` launches that the build lane cannot,
/// on this host, right now.
///
/// Empty on a host with no kernel fence: there is no lane there for a
/// program to be outside of, and the lookup below finds nothing on Windows
/// (the shared resolver hands back the bare name for `CreateProcess` to
/// search), so reporting from it would call every program missing.
#[cfg(feature = "confine")]
#[must_use]
pub fn unlaunchable(repo_dir: &Path) -> Vec<Unlaunchable> {
    if !crate::confined_exec::kernel_fs_fence_available() {
        return Vec::new();
    }
    let path = std::env::join_paths(build_search_path(
        super::configured_roots(),
        crate::confined_exec::build_base_path(),
    ))
    .ok();
    unlaunchable_with(
        &crate::tooling::needed_programs(repo_dir),
        &build_read_roots(),
        |name| resolve_on_path(path.as_deref(), name),
    )
}

/// Always empty: a build without the confinement backend has no build lane for a
/// program to be outside of (#4018).
#[cfg(not(feature = "confine"))]
#[must_use]
pub fn unlaunchable(_repo_dir: &Path) -> Vec<Unlaunchable> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots() -> Vec<PathBuf> {
        [
            "/usr/bin",
            "/opt",
            "/home/op/.cargo/bin",
            "/home/op/toolchains/node-abc",
        ]
        .iter()
        .map(PathBuf::from)
        .collect()
    }

    #[test]
    fn a_program_is_launchable_only_under_a_root_a_build_may_read() {
        let roots = roots();
        let denial = |path: &str| launch_denial(Some(Path::new(path)), &roots);
        assert_eq!(denial("/usr/bin/git"), None);
        assert_eq!(denial("/opt/homebrew/Cellar/node/22/bin/node"), None);
        assert_eq!(denial("/home/op/toolchains/node-abc/bin/node"), None);
        assert_eq!(
            denial("/home/op/.nvm/versions/node/v22/bin/node"),
            Some(LaunchDenial::OutsideReadSet)
        );
        // A sibling whose name merely starts the same is not under the root.
        assert_eq!(
            denial("/usr/bin-evil/git"),
            Some(LaunchDenial::OutsideReadSet)
        );
        assert_eq!(launch_denial(None, &roots), Some(LaunchDenial::NotFound));
    }

    /// A build searches its admitted toolchains first. Resolved on the path
    /// `unlaunchable` composes, a program that was admitted is found at its
    /// admitted copy. Resolved on the operator's own `PATH`, as it used to
    /// be, it is found where the operator's shell finds it and is
    /// recommended for admission again.
    #[test]
    fn an_admitted_program_is_found_where_a_build_finds_it_and_not_reported_again() {
        let executables = [
            "/home/op/toolchains/node-abc/bin/node",
            "/home/op/.nvm/versions/node/v22/bin/node",
        ];
        let found_on = |dirs: Vec<PathBuf>| {
            move |name: &str| {
                dirs.iter()
                    .map(|dir| dir.join(name))
                    .find(|file| executables.iter().any(|exe| Path::new(exe) == file))
            }
        };
        let operator: Vec<PathBuf> = ["/home/op/.nvm/versions/node/v22/bin", "/usr/bin"]
            .iter()
            .map(PathBuf::from)
            .collect();
        let lane = build_search_path(["/home/op/toolchains/node-abc", "/usr"], operator.clone());
        assert_eq!(
            lane,
            [
                PathBuf::from("/home/op/toolchains/node-abc/bin"),
                "/usr/bin".into(),
                "/home/op/.nvm/versions/node/v22/bin".into(),
            ],
            "each signed root's bin first, in order, and nothing twice"
        );
        let names = ["node".to_string()];

        assert_eq!(unlaunchable_with(&names, &roots(), found_on(lane)), []);
        let on_the_operators = unlaunchable_with(&names, &roots(), found_on(operator));
        assert_eq!(on_the_operators[0].denial, LaunchDenial::OutsideReadSet);
    }

    #[test]
    fn only_the_needed_programs_a_build_cannot_launch_are_reported() {
        let names: Vec<String> = ["cargo", "node", "npm", "pnpm"]
            .iter()
            .map(|n| (*n).to_string())
            .collect();
        let found = unlaunchable_with(&names, &roots(), |name| match name {
            "cargo" => Some("/home/op/.cargo/bin/cargo".into()),
            "node" => Some("/home/op/.nvm/versions/node/v22/bin/node".into()),
            // A wrapper under a readable root is launchable; what it runs is
            // its own entry in the list.
            "npm" => Some("/usr/bin/npm".into()),
            _ => None,
        });
        assert_eq!(
            found,
            [
                Unlaunchable {
                    name: "node".into(),
                    path: Some("/home/op/.nvm/versions/node/v22/bin/node".into()),
                    denial: LaunchDenial::OutsideReadSet,
                },
                Unlaunchable {
                    name: "pnpm".into(),
                    path: None,
                    denial: LaunchDenial::NotFound,
                },
            ]
        );
    }
}
