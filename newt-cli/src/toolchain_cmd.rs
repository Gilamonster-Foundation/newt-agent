//! `newt toolchain` — guided toolchain admission (#3371).
//!
//! `check` lists the programs this repository's build launches that the
//! confined build lane cannot. `admit` does the three steps an operator used
//! to do by hand: curate a private copy of a toolchain in a directory the
//! policy loader will accept, pin it by its tree id, and add it to
//! `ocap/toolchains.toml`. It then hands off to the existing signing step.
//!
//! Only the operator, at a terminal, can approve. This command is not a model
//! tool, never creates a key, and writes the policy once, already signed.

use std::io::IsTerminal as _;
use std::path::{Component, Path, PathBuf};

use anyhow::{ensure, Context, Result};
use clap::Subcommand;
use newt_core::toolchains::{self, launch, Root};

#[derive(Subcommand, Debug)]
pub enum ToolchainCmd {
    /// List the programs this repository's build launches that the confined
    /// build lane cannot launch, and why.
    Check {
        /// The repository to check (default: the current directory).
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
    },
    /// Copy a toolchain into a curated directory, pin its content identity,
    /// add it to the operator toolchain policy, then review and sign the
    /// policy on this terminal.
    Admit {
        /// A program on PATH (`node`), or a toolchain directory holding `bin/`.
        /// Omitted: each program this repository's build launches that the
        /// build lane cannot, one admission and one signature prompt each.
        toolchain: Option<String>,
        /// Where curated toolchains are kept (default:
        /// `~/.local/share/newt/toolchains`). Not under `/tmp`, `/dev` or the
        /// newt config directory.
        #[arg(long, value_name = "DIR")]
        into: Option<PathBuf>,
        /// Put the new root in this approved root's place in PATH order,
        /// instead of after every approved root.
        #[arg(long, value_name = "ROOT", requires = "toolchain")]
        replace: Option<String>,
    },
}

/// What both subcommands say on a host with no confined build lane.
const NO_LANE: &str = "this host has no confined build lane (it needs Landlock on Linux or \
                       Seatbelt on macOS), so there is no toolchain policy to check or admit to";

pub fn run(cmd: &ToolchainCmd) -> Result<()> {
    if !newt_core::confined_exec::kernel_fs_fence_available() {
        // Said plainly, and not as an empty list: "the lane can launch every
        // program" would be false where there is no lane.
        return match cmd {
            ToolchainCmd::Check { .. } => {
                println!("newt toolchain: {NO_LANE}.");
                Ok(())
            }
            ToolchainCmd::Admit { .. } => anyhow::bail!("{NO_LANE}"),
        };
    }
    match cmd {
        ToolchainCmd::Check { dir } => check(dir.as_deref().unwrap_or(Path::new("."))),
        ToolchainCmd::Admit {
            toolchain: Some(toolchain),
            into,
            replace,
        } => admit(toolchain, into.as_deref(), replace.as_deref()),
        ToolchainCmd::Admit {
            toolchain: None,
            into,
            ..
        } => {
            let needed = admittable(&launch::unlaunchable(Path::new(".")));
            if needed.is_empty() {
                println!(
                    "The build lane can launch every installed program this repository's build names; nothing to admit."
                );
            }
            // One at a time: each is its own review and its own signature.
            needed
                .iter()
                .try_for_each(|name| admit(name, into.as_deref(), None))
        }
    }
}

/// The programs worth offering: found on PATH, outside what a build may
/// read. One that is not installed at all has nothing to copy.
fn admittable(found: &[launch::Unlaunchable]) -> Vec<String> {
    found
        .iter()
        .filter(|program| program.denial == launch::LaunchDenial::OutsideReadSet)
        .map(|program| program.name.clone())
        .collect()
}

/// One line per program the build lane cannot launch, with the command that
/// admits it. Shared with `newt doctor`.
pub(crate) fn check_lines(found: &[launch::Unlaunchable]) -> Vec<String> {
    found
        .iter()
        .map(|program| match (&program.path, program.denial) {
            (Some(path), denial) => format!(
                "  {}: {} ({}); admit it with `newt toolchain admit {}`",
                program.name,
                denial.explain(),
                path.display(),
                program.name
            ),
            (None, denial) => format!("  {}: {}", program.name, denial.explain()),
        })
        .collect()
}

fn check(dir: &Path) -> Result<()> {
    let found = launch::unlaunchable(dir);
    if found.is_empty() {
        println!("The build lane can launch every program this repository's build names.");
        return Ok(());
    }
    println!("Programs this repository's build launches that the build lane cannot:");
    for line in check_lines(&found) {
        println!("{line}");
    }
    Ok(())
}

fn admit(toolchain: &str, into: Option<&Path>, replace: Option<&str>) -> Result<()> {
    let config =
        newt_core::Config::user_config_dir().context("cannot resolve operator config directory")?;
    // Both refusals come before anything is copied: an admission nobody can
    // approve must not leave a directory behind.
    newt_identity::load_user_key(&config.join("identity.pem"))
        .context("existing operator identity required; no key created")?;
    ensure!(
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        "newt toolchain admit requires an operator terminal and explicit approval; nothing changed"
    );
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let (prefix, label) = source_prefix(toolchain, std::env::var_os("PATH").as_deref())?;
    refuse_shared_prefix(&prefix, home.as_deref())?;
    let parent = match into {
        Some(dir) => dir.to_path_buf(),
        None => home
            .as_deref()
            .context("no home directory; pass --into <DIR>")?
            .join(".local/share/newt/toolchains"),
    };
    let curated = curate(&prefix, &parent, &label)?;
    println!(
        "Curated {} from {}: {} file(s), {} wrapper(s) for links.",
        curated.root.display(),
        prefix.display(),
        curated.files,
        curated.wrappers
    );
    for skipped in &curated.skipped {
        println!("  not copied: {skipped}");
    }
    let source = config.join("ocap/toolchains.toml");
    let existing = match std::fs::read_to_string(&source) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("cannot read operator toolchain policy"),
    };
    let signed = toolchains::with_root(
        existing.as_deref(),
        Root {
            path: curated.root.to_string_lossy().into_owned(),
            expected_tree: Some(curated.tree),
        },
        replace,
    )
    .and_then(|proposed| crate::doctor::toolchains::sign(Some(&proposed)));
    if signed.is_err() && curated.created {
        // Nothing references the copy; do not leave it for the operator to find.
        let _ = std::fs::remove_dir_all(&curated.root);
    }
    signed
}

/// The toolchain directory `toolchain` names, and a label for its curated
/// copy. A directory is itself. A program is the directory above the `bin/`
/// its real file lives in, so a version manager's shim resolves to the
/// version it selects.
fn source_prefix(toolchain: &str, path: Option<&std::ffi::OsStr>) -> Result<(PathBuf, String)> {
    let named = Path::new(toolchain);
    if named.is_dir() {
        let prefix = std::fs::canonicalize(named)?;
        let label = label_for(
            prefix
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("toolchain"),
        );
        return Ok((prefix, label));
    }
    ensure!(
        !toolchain.contains(std::path::MAIN_SEPARATOR),
        "{toolchain} is not a directory; name a program on PATH or a toolchain directory"
    );
    let program = launch::resolve_on_path(path, toolchain)
        .with_context(|| format!("{toolchain} is not on PATH"))?;
    let prefix = prefix_of(&program).with_context(|| {
        format!(
            "{} is not inside a bin/ directory; name the toolchain directory instead",
            program.display()
        )
    })?;
    Ok((prefix, label_for(toolchain)))
}

/// `<prefix>/bin/<program>` → `<prefix>`. Pure.
fn prefix_of(program: &Path) -> Option<PathBuf> {
    let bin = program.parent()?;
    (bin.file_name()? == "bin").then(|| bin.parent().map(Path::to_path_buf))?
}

/// A directory-name-safe label. Pure.
fn label_for(name: &str) -> String {
    let label: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let label = label.trim_matches(['-', '.']).to_string();
    if label.is_empty() {
        "toolchain".to_string()
    } else {
        label
    }
}

/// Prefixes that hold many unrelated programs. Copying one would admit all of
/// them under one tree id, which no review could mean. Pure.
fn refuse_shared_prefix(prefix: &Path, home: Option<&Path>) -> Result<()> {
    const SHARED: [&str; 6] = [
        "/",
        "/usr",
        "/usr/local",
        "/opt",
        "/opt/homebrew",
        "/opt/local",
    ];
    ensure!(
        !SHARED.iter().any(|shared| prefix == Path::new(shared)) && Some(prefix) != home,
        "{} holds many unrelated programs; name a directory that holds only this toolchain",
        prefix.display()
    );
    Ok(())
}

/// One entry of a toolchain's source tree, as the scan found it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Dir,
    File {
        mode: u32,
    },
    /// A symlink whose target is a file inside the tree.
    LinkToFile {
        target: PathBuf,
        executable: bool,
    },
    /// A symlink to a directory, or to anything outside the tree.
    LinkElsewhere,
    Special,
}

/// What to write into the curated copy. Paths are relative to its root.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Op {
    Dir(PathBuf),
    Copy {
        to: PathBuf,
        from: PathBuf,
        mode: u32,
    },
    /// A script that execs `exec`, a path relative to the script's directory.
    Wrapper {
        at: PathBuf,
        exec: PathBuf,
    },
}

/// Turn a scanned tree into the operations that reproduce it as a tree the
/// policy loader accepts: regular files and directories only, nothing group-
/// or other-writable, no links of either kind. Pure.
///
/// A link to an executable becomes a wrapper script, not a copy: a launcher
/// such as `bin/npm` finds its own modules relative to where its real file
/// lives, so its bytes at the link's location would not run.
fn plan(entries: &[(PathBuf, Entry)]) -> (Vec<Op>, Vec<String>) {
    let (mut ops, mut skipped) = (Vec::new(), Vec::new());
    for (path, entry) in entries {
        match entry {
            Entry::Dir => ops.push(Op::Dir(path.clone())),
            Entry::File { mode } => ops.push(Op::Copy {
                to: path.clone(),
                from: path.clone(),
                mode: clamp(*mode),
            }),
            Entry::LinkToFile {
                target,
                executable: true,
            } => ops.push(Op::Wrapper {
                at: path.clone(),
                exec: relative(path.parent().unwrap_or(Path::new("")), target),
            }),
            Entry::LinkToFile {
                target,
                executable: false,
            } => ops.push(Op::Copy {
                to: path.clone(),
                from: target.clone(),
                mode: 0o644,
            }),
            Entry::LinkElsewhere => skipped.push(format!(
                "{} (a link to a directory or out of the toolchain)",
                path.display()
            )),
            Entry::Special => skipped.push(format!("{} (not a file or directory)", path.display())),
        }
    }
    (ops, skipped)
}

/// Owner-readable, never group- or other-writable, no setuid or sticky bits.
fn clamp(mode: u32) -> u32 {
    (mode & 0o755) | 0o400
}

/// `target` as seen from `from_dir`, both relative to one root. Pure.
fn relative(from_dir: &Path, target: &Path) -> PathBuf {
    let from: Vec<Component<'_>> = from_dir.components().collect();
    let to: Vec<Component<'_>> = target.components().collect();
    let shared = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    std::iter::repeat_n(Component::ParentDir, from.len() - shared)
        .chain(to[shared..].iter().copied())
        .collect()
}

/// The script a link to an executable becomes. The target is appended as a
/// quoted word of its own, after the double quotes that hold the script's
/// directory: a `$`, a backtick or a quote in a file's name is part of the
/// name, and inside those quotes the shell would have expanded it.
fn wrapper_text(exec: &Path) -> String {
    format!(
        "#!/bin/sh\nexec \"$(dirname \"$0\")\"/{} \"$@\"\n",
        newt_mcp_config::mcp::shell_quote_arg(&exec.to_string_lossy())
    )
}

struct Curated {
    root: PathBuf,
    tree: content_addressable::ContentId,
    files: usize,
    wrappers: usize,
    skipped: Vec<String>,
    /// False when an identical copy was already there and was reused.
    created: bool,
}

/// Copy `prefix` into `<parent>/<label>-<tree id tail>`. The copy is built in
/// a staging directory beside its final place and renamed in, so the final
/// path only ever holds a complete tree.
fn curate(prefix: &Path, parent: &Path, label: &str) -> Result<Curated> {
    ensure!(
        prefix.join("bin").is_dir(),
        "{} has no bin/ directory",
        prefix.display()
    );
    create_dirs(parent)?;
    let parent = std::fs::canonicalize(parent)?;
    // A name of this run's own, created here and only if nothing is there.
    // Whatever already has a name was made by something else: it is neither
    // built into nor removed, here or in the cleanup below, which runs only
    // once this create has succeeded.
    let staging = parent.join(format!(
        ".{label}.staging-{}",
        newt_core::atomic_fs::unique_suffix()
    ));
    create_dir(&staging)?;
    let built = build(prefix, &staging);
    let (files, wrappers, skipped) = match built {
        Ok(counts) => counts,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(error);
        }
    };
    let finish = || -> Result<Curated> {
        let tree = newt_core::tool_tree::digest(&staging)?.cid;
        let id = tree.to_string();
        let tail = &id[id.len().saturating_sub(12)..];
        let root = parent.join(format!("{label}-{tail}"));
        let created = !root.exists();
        if created {
            std::fs::rename(&staging, &root)?;
        } else {
            // Same label and same tree id tail: it must be the same tree.
            ensure!(
                newt_core::tool_tree::digest(&root)?.cid == tree,
                "{} exists and differs from this toolchain",
                root.display()
            );
            std::fs::remove_dir_all(&staging)?;
        }
        Ok(Curated {
            root,
            tree,
            files,
            wrappers,
            skipped,
            created,
        })
    };
    finish().inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&staging);
    })
}

/// Scan `prefix` and write its curated form under `staging`, a directory
/// that exists and is empty.
fn build(prefix: &Path, staging: &Path) -> Result<(usize, usize, Vec<String>)> {
    // Held open from before the scan: every file is copied through this
    // handle, so what is copied lies beneath the tree that was scanned.
    let source = Source::open(prefix)?;
    let mut entries = Vec::new();
    scan(prefix, prefix, &mut entries)?;
    let (ops, skipped) = plan(&entries);
    let (mut files, mut wrappers) = (0, 0);
    for op in &ops {
        match op {
            // Parents come before children, so each is created exactly once.
            Op::Dir(path) => create_dir(&staging.join(path))?,
            Op::Copy { to, from, mode } => {
                source
                    .copy(from, &staging.join(to))
                    .with_context(|| format!("copying {}", from.display()))?;
                set_mode(&staging.join(to), *mode)?;
                files += 1;
            }
            Op::Wrapper { at, exec } => {
                use std::io::Write as _;
                new_file(&staging.join(at))?.write_all(wrapper_text(exec).as_bytes())?;
                set_mode(&staging.join(at), 0o755)?;
                wrappers += 1;
            }
        }
    }
    Ok((files, wrappers, skipped))
}

/// A toolchain's source tree, held open. The scan classifies each entry by
/// its path, and a path can name something else by the time it is copied: a
/// file swapped for a link to anything the operator can read would land in
/// the curated root as a regular file a build may read. A copy through this
/// handle opens the scanned name without following a link at it and without
/// leaving the tree, so that swap fails the admission instead.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct Source(newt_core::fs_cap::WorkspaceDir);
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
struct Source;

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Source {
    fn open(prefix: &Path) -> Result<Self> {
        // On macOS each directory on the way down is opened, not just
        // searched, so one the operator cannot list stops it here.
        newt_core::fs_cap::WorkspaceDir::open_root(prefix)
            .map(Self)
            .with_context(|| {
                format!(
                    "opening {} (it and every directory above it must be readable)",
                    prefix.display()
                )
            })
    }

    /// Copy the regular file at `from`, a path inside the tree, to the new
    /// file `to`. The bytes are written, never linked or cloned by name.
    fn copy(&self, from: &Path, to: &Path) -> Result<()> {
        let mut read = self.0.open_regular(from, true)?;
        std::io::copy(&mut read, &mut new_file(to)?)?;
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl Source {
    fn open(_: &Path) -> Result<Self> {
        anyhow::bail!("toolchain admission is unavailable on this platform")
    }

    fn copy(&self, _: &Path, _: &Path) -> Result<()> {
        anyhow::bail!("toolchain admission is unavailable on this platform")
    }
}

/// Create `path` as a new file. Something already there is an error.
fn new_file(path: &Path) -> Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))
}

/// Walk `dir` without following links, parents before children, in name order.
fn scan(root: &Path, dir: &Path, entries: &mut Vec<(PathBuf, Entry)>) -> Result<()> {
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<std::io::Result<_>>()?;
    names.sort();
    for path in names {
        let rel = path.strip_prefix(root)?.to_path_buf();
        let meta = std::fs::symlink_metadata(&path)?;
        let kind = meta.file_type();
        if kind.is_dir() {
            entries.push((rel, Entry::Dir));
            scan(root, &path, entries)?;
        } else if kind.is_file() {
            entries.push((
                rel,
                Entry::File {
                    mode: mode_of(&meta),
                },
            ));
        } else if kind.is_symlink() {
            entries.push((rel, link_entry(root, &path)));
        } else {
            entries.push((rel, Entry::Special));
        }
    }
    Ok(())
}

/// What a symlink resolves to, relative to the tree it is in.
fn link_entry(root: &Path, link: &Path) -> Entry {
    let Ok(real) = std::fs::canonicalize(link) else {
        return Entry::LinkElsewhere;
    };
    match (real.strip_prefix(root), std::fs::metadata(&real)) {
        (Ok(target), Ok(meta)) if meta.is_file() => Entry::LinkToFile {
            target: target.to_path_buf(),
            executable: mode_of(&meta) & 0o111 != 0,
        },
        _ => Entry::LinkElsewhere,
    }
}

#[cfg(unix)]
fn mode_of(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode()
}
#[cfg(not(unix))]
fn mode_of(_: &std::fs::Metadata) -> u32 {
    0o644
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    Ok(std::fs::set_permissions(
        path,
        std::fs::Permissions::from_mode(mode),
    )?)
}
#[cfg(not(unix))]
fn set_mode(_: &Path, _: u32) -> Result<()> {
    anyhow::bail!("toolchain admission is unavailable on this platform")
}

/// Create `dir` and any missing parents, none group- or other-writable.
fn create_dirs(dir: &Path) -> Result<()> {
    make_dir(dir, true)
}

/// Create the one directory `dir`, not group- or other-writable. Its parent
/// must exist, and anything already at `dir`, a link included, is an error:
/// a directory this makes is one nothing else made.
fn create_dir(dir: &Path) -> Result<()> {
    make_dir(dir, false)
}

fn make_dir(dir: &Path, recursive: bool) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(recursive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o755);
    }
    builder
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(entries: &[(&str, Entry)]) -> Vec<(PathBuf, Entry)> {
        entries
            .iter()
            .map(|(path, entry)| (PathBuf::from(path), entry.clone()))
            .collect()
    }

    /// The shape a Node distribution has: a real binary, launchers that are
    /// links into `lib/`, and a data link.
    #[test]
    fn a_curated_tree_has_no_links_and_nothing_others_can_write() {
        let (ops, skipped) = plan(&tree(&[
            ("bin", Entry::Dir),
            ("bin/node", Entry::File { mode: 0o100_775 }),
            (
                "bin/npm",
                Entry::LinkToFile {
                    target: "lib/node_modules/npm/bin/npm-cli.js".into(),
                    executable: true,
                },
            ),
            (
                "share/doc/LICENSE",
                Entry::LinkToFile {
                    target: "LICENSE".into(),
                    executable: false,
                },
            ),
            ("bin/corepack-cache", Entry::LinkElsewhere),
            ("var/run.sock", Entry::Special),
            ("etc/setuid-tool", Entry::File { mode: 0o104_777 }),
        ]));
        assert_eq!(
            ops,
            [
                Op::Dir("bin".into()),
                Op::Copy {
                    to: "bin/node".into(),
                    from: "bin/node".into(),
                    mode: 0o755,
                },
                Op::Wrapper {
                    at: "bin/npm".into(),
                    exec: "../lib/node_modules/npm/bin/npm-cli.js".into(),
                },
                Op::Copy {
                    to: "share/doc/LICENSE".into(),
                    from: "LICENSE".into(),
                    mode: 0o644,
                },
                Op::Copy {
                    to: "etc/setuid-tool".into(),
                    from: "etc/setuid-tool".into(),
                    mode: 0o755,
                },
            ]
        );
        for op in &ops {
            if let Op::Copy { mode, .. } = op {
                assert_eq!(mode & 0o7022, 0, "{op:?}");
            }
        }
        assert_eq!(skipped.len(), 2, "{skipped:?}");
        assert!(skipped[0].contains("bin/corepack-cache"));
        assert!(skipped[1].contains("var/run.sock"));
    }

    #[test]
    fn a_wrapper_execs_its_target_relative_to_its_own_directory() {
        for (from, target, expected) in [
            (
                "bin",
                "lib/node_modules/npm/bin/npm-cli.js",
                "../lib/node_modules/npm/bin/npm-cli.js",
            ),
            ("bin", "bin/node", "node"),
            ("", "bin/node", "bin/node"),
            ("a/b", "a/c/tool", "../c/tool"),
        ] {
            assert_eq!(
                relative(Path::new(from), Path::new(target)),
                PathBuf::from(expected),
                "{from} → {target}"
            );
        }
        assert_eq!(
            wrapper_text(Path::new("../lib/npm-cli.js")),
            "#!/bin/sh\nexec \"$(dirname \"$0\")\"/../lib/npm-cli.js \"$@\"\n"
        );
    }

    /// A target's name is the name of a file, whatever characters are in it.
    /// The shell's own word parser reads each wrapper's target back as the
    /// exact path: nothing in it is expanded, and nothing ends the word.
    #[test]
    fn a_wrapper_names_its_target_literally_whatever_the_name_holds() {
        for name in [
            "../lib/we$ird.sh",
            "../lib/$(touch pwned).sh",
            "../lib/back`tick`.sh",
            "../lib/dou\"ble.sh",
            "../lib/sin'gle.sh",
            "../lib/back\\\\slash.sh",
            "../lib/two words.sh",
        ] {
            let text = wrapper_text(Path::new(name));
            let word = text
                .strip_prefix("#!/bin/sh\nexec \"$(dirname \"$0\")\"/")
                .and_then(|rest| rest.strip_suffix(" \"$@\"\n"))
                .unwrap_or_else(|| panic!("the wrapper's shape: {text}"));
            assert_eq!(
                newt_core::shell_inspect::literal_shell_word(word).ok(),
                Some(name.to_string()),
                "{text}"
            );
        }
    }

    /// Real filesystem, because "a name that became a link is not followed"
    /// is a property of how a file is opened, which no fake can show. It
    /// grounds the pure `plan` tests above: a plan is made from a scan, and
    /// this is what stops a copy acting on a name that no longer holds what
    /// the scan saw.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_file_that_became_a_link_after_the_scan_is_refused_not_copied() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let (prefix, staging) = (dir.join("tool"), dir.join("staging"));
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::create_dir(&staging).unwrap();
        std::fs::write(prefix.join("bin/tool"), "a program").unwrap();
        std::fs::write(dir.join("outside.txt"), "not part of the toolchain").unwrap();
        let source = Source::open(&prefix).unwrap();

        let from = Path::new("bin/tool");
        source.copy(from, &staging.join("copied")).unwrap();
        assert_eq!(
            std::fs::read_to_string(staging.join("copied")).unwrap(),
            "a program"
        );
        assert!(
            source.copy(from, &staging.join("copied")).is_err(),
            "and a copy never writes over a file that is there"
        );

        std::fs::remove_file(prefix.join("bin/tool")).unwrap();
        std::os::unix::fs::symlink(dir.join("outside.txt"), prefix.join("bin/tool")).unwrap();
        assert!(source.copy(from, &staging.join("swapped")).is_err());
        assert!(!staging.join("swapped").exists());
    }

    /// Real filesystem: that a create fails when the name is taken is the
    /// kernel's guarantee. What is already at a staging name was made by
    /// something else, so it is neither built into nor removed.
    #[cfg(unix)]
    #[test]
    fn a_directory_or_a_link_already_at_a_staging_name_is_refused_and_left_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::create_dir(at("taken")).unwrap();
        std::fs::write(at("taken").join("kept"), "someone else's").unwrap();
        std::fs::create_dir(at("elsewhere")).unwrap();
        std::os::unix::fs::symlink(at("elsewhere"), at("link")).unwrap();

        assert!(create_dir(&at("taken")).is_err());
        assert!(create_dir(&at("link")).is_err());

        assert!(at("taken").join("kept").exists());
        assert!(std::fs::read_dir(at("elsewhere")).unwrap().next().is_none());
        create_dir(&at("free")).unwrap();
        assert!(at("free").is_dir());
    }

    #[test]
    fn a_program_names_the_directory_above_its_bin() {
        assert_eq!(
            prefix_of(Path::new("/home/op/.nvm/versions/node/v22.1.0/bin/node")),
            Some("/home/op/.nvm/versions/node/v22.1.0".into())
        );
        assert_eq!(prefix_of(Path::new("/home/op/tools/node")), None);
        assert_eq!(prefix_of(Path::new("/node")), None);
    }

    #[test]
    fn a_prefix_shared_by_unrelated_programs_is_refused() {
        let home = Path::new("/home/op");
        for shared in ["/", "/usr", "/usr/local", "/opt/homebrew", "/home/op"] {
            let refused = refuse_shared_prefix(Path::new(shared), Some(home));
            assert!(refused.is_err(), "{shared}");
        }
        for own in [
            "/opt/homebrew/Cellar/node/22.1.0",
            "/home/op/.nvm/versions/node/v22.1.0",
        ] {
            assert!(
                refuse_shared_prefix(Path::new(own), Some(home)).is_ok(),
                "{own}"
            );
        }
    }

    #[test]
    fn a_label_is_safe_as_a_directory_name() {
        assert_eq!(label_for("node"), "node");
        assert_eq!(label_for("v22.1.0"), "v22.1.0");
        assert_eq!(label_for("../../etc"), "etc");
        assert_eq!(label_for("my tool!"), "my-tool");
        assert_eq!(label_for("///"), "toolchain");
    }

    #[test]
    fn with_no_name_only_installed_programs_outside_the_read_set_are_admitted() {
        let found = [
            launch::Unlaunchable {
                name: "node".into(),
                path: Some("/home/op/.nvm/versions/node/v22/bin/node".into()),
                denial: launch::LaunchDenial::OutsideReadSet,
            },
            launch::Unlaunchable {
                name: "pnpm".into(),
                path: None,
                denial: launch::LaunchDenial::NotFound,
            },
        ];
        assert_eq!(admittable(&found), ["node"]);
        assert!(admittable(&[]).is_empty());
    }

    #[test]
    fn check_names_the_command_that_admits_each_program() {
        let lines = check_lines(&[
            launch::Unlaunchable {
                name: "node".into(),
                path: Some("/home/op/.nvm/versions/node/v22/bin/node".into()),
                denial: launch::LaunchDenial::OutsideReadSet,
            },
            launch::Unlaunchable {
                name: "pnpm".into(),
                path: None,
                denial: launch::LaunchDenial::NotFound,
            },
        ]);
        assert!(
            lines[0].contains("`newt toolchain admit node`"),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("outside the roots a build may read"));
        assert_eq!(lines[1], "  pnpm: not on PATH");
    }
}
