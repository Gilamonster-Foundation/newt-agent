//! Shell execution for run_command and lifecycle: environment, confinement,
//! host-process lifetime, and shell-envelope interpretation.

use super::super::content_spill::{self, SpillStore};
use super::super::display::ToolPresentation;
#[cfg(any(test, feature = "confine"))]
use super::denial_recovery_hint;
use super::output_budget::{
    self, cap_model_output, cap_model_output_with_handle, max_output_tokens, output_head_tokens,
};
use super::{
    denial_context, full_access_requested, ocap_disabled, resolve_tool_alias, AliasOutcome,
};
#[cfg(feature = "confine")]
use super::{permission_granted_result, requests_are_replay_safe};
use crate::agentic::{LiveOutputRelay, LiveOutputSession};
use crate::ExecOutcome;
#[cfg(feature = "confine")]
use newt_policy::permissions::PermissionDecision;
use newt_policy::permissions::{DenialKind, PermissionGate, PermissionRequest};

/// The operator's `/venv use` choice for this session, which wins over the
/// launch-time `NEWT_VENV` / `$VIRTUAL_ENV`. Process-wide, like the
/// environment it overrides: one newt process runs one operator's session.
static SESSION_VENV: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// Select (`Some`) or clear (`None`) the session venv. Clearing falls back to
/// the launch-time venv, which `/venv off` does not revoke: that one was a
/// per-invocation operator grant.
pub fn set_session_venv(venv: Option<&std::path::Path>) {
    let venv = venv.map(|path| path.to_string_lossy().into_owned());
    *SESSION_VENV
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = venv;
}

/// The venv `/venv use` selected, if any.
#[must_use]
pub fn selected_venv() -> Option<String> {
    SESSION_VENV
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// The venv this session's commands run in: `/venv use`, then `NEWT_VENV`
/// (`--venv`), then an already-activated `$VIRTUAL_ENV`. The one reader, so
/// the confined env, the host prefix and the ambient route cannot disagree.
#[must_use]
pub fn active_venv() -> Option<String> {
    selected_venv()
        .or_else(|| std::env::var("NEWT_VENV").ok())
        .or_else(|| std::env::var("VIRTUAL_ENV").ok())
}

pub fn venv_cmd_prefix() -> Option<String> {
    #[cfg(test)]
    if super::command_probe::with_io(|_| ()).is_some() {
        return venv_prefix(None, None, None);
    }
    let venv = active_venv();
    let exec_paths = std::env::var("NEWT_EXEC_PATHS").ok();
    venv_prefix(
        venv.as_deref(),
        exec_paths.as_deref(),
        carried_tools_dir().as_deref(),
    )
}

/// [`venv_cmd_prefix`] with its inputs given: the `export …;` text for the host shell, or
/// None when there is nothing to export. The carried pack is a PATH entry like the others,
/// so a host with only a pack still gets its `export PATH`.
fn venv_prefix(
    venv: Option<&str>,
    exec_paths: Option<&str>,
    tools: Option<&std::path::Path>,
) -> Option<String> {
    // sh single-quoting: wrap in '', escape any ' as '\''
    let q = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));

    // The dirs to prepend to PATH: venv/bin, then exec-paths, then the carried tools.
    let path_dirs = exec_path_dirs(venv, exec_paths, tools);
    let mut prefix = String::new();

    if let Some(venv) = venv {
        prefix.push_str(&format!("export VIRTUAL_ENV={}; ", q(venv)));
    }

    if !path_dirs.is_empty() {
        let quoted: Vec<String> = path_dirs.iter().map(|d| q(d)).collect();
        prefix.push_str(&format!("export PATH={}:\"$PATH\"; ", quoted.join(":")));
    }

    if prefix.is_empty() {
        None
    } else {
        Some(prefix)
    }
}

/// The directories a shell puts ahead of the host's `PATH`, in order (#3151): the venv's
/// `bin`, then the operator's explicit `NEWT_EXEC_PATHS` roots, then the carried tools
/// installed beside newt, so an explicit root keeps precedence over the pack. One list
/// for the host shell, the confined shell and the grant resolution, which all read it.
fn exec_path_dirs(
    venv: Option<&str>,
    exec_paths: Option<&str>,
    tools: Option<&std::path::Path>,
) -> Vec<String> {
    let mut dirs: Vec<String> = Vec::new();
    if let Some(venv) = venv {
        dirs.push(format!("{venv}/bin"));
    }
    if let Some(paths) = exec_paths {
        dirs.extend(
            paths
                .split(':')
                .filter(|dir| !dir.is_empty())
                .map(str::to_string),
        );
    }
    if let Some(tools) = tools {
        dirs.push(tools.to_string_lossy().into_owned());
    }
    dirs
}

/// The pack of carried commands installed beside the newt executable (`<dir>/tools`), if
/// there is one (#3151): GNU-compatible `date` and `grep -P`, for a host whose own are BSD.
/// macOS uses the pack to supply GNU commands. Linux keeps its host search
/// order. Standalone Brush and the Windows ambient worker set their own PATH.
pub(crate) fn carried_tools_dir() -> Option<std::path::PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    carried_tools_dir_beside(
        &std::env::current_exe().ok()?,
        real_path,
        std::path::Path::is_dir,
    )
}

/// `std::fs::canonicalize`, as a plain function: the generic one is not usable where a
/// callee wants `Fn(&Path)` for every lifetime.
fn real_path(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    std::fs::canonicalize(path)
}

/// `tools` beside `executable`, looked up through any symlink: a package manager that
/// links `newt` into a shared `bin` keeps the pack beside the real file, and macOS
/// reports the link's own path for `current_exe`. `canonicalize` and `is_dir` are the
/// filesystem, given so the rule is testable without one. The result is absolute, or
/// nothing: a relative `tools` would resolve against the model-writable working directory.
fn carried_tools_dir_beside(
    executable: &std::path::Path,
    canonicalize: impl Fn(&std::path::Path) -> std::io::Result<std::path::PathBuf>,
    is_dir: impl Fn(&std::path::Path) -> bool,
) -> Option<std::path::PathBuf> {
    let real = canonicalize(executable).unwrap_or_else(|_| executable.to_path_buf());
    let dir = crate::ambient_brush::tools_dir(&real);
    (dir.is_absolute() && is_dir(&dir)).then_some(dir)
}

/// Build the venv/exec-path environment as a `{KEY:VALUE}` map for the confined
/// shell's structured `env` seam (agent-bridle, newt #783).
///
/// Same inputs as [`venv_cmd_prefix`] — `NEWT_VENV` (preferred) or
/// `$VIRTUAL_ENV`, plus `NEWT_EXEC_PATHS` — but delivered as host-supplied env
/// vars set directly on the spawned child instead of `export …;` text prepended
/// to the command. The `export` form is the #783 root cause: `export` is a
/// shell builtin, not a program, so the confined safe-subset engine refuses it
/// on a compound command (`a; b | c`). Passing the vars through the env seam
/// sidesteps that entirely and never touches the command text.
///
/// `PATH` is the venv `bin`, then any `NEWT_EXEC_PATHS` dirs, then the carried pack
/// beside newt (#3151), *prepended* to the inherited host `PATH`: the env seam sets the
/// value additively over the child's ambient environment, so we read the host `PATH` here
/// and build the full string rather than relying on a `$PATH` expansion inside the value.
/// Returns an empty map when neither input is set (no env key is sent).
///
/// This is the CANDIDATE environment: the pack is in it whenever it exists, which is what
/// exec pinning resolves names against at startup. A confined command is dispatched with
/// [`confined_dispatch_args`], which keeps the pack out unless it was pinned.
pub(super) fn venv_env_map() -> std::collections::BTreeMap<String, String> {
    env_map(carried_tools_dir().as_deref())
}

/// The environment variable that publishes a session's child `TMPDIR` to the
/// confined shell seam ([`venv_env_map`] reads it and sets `TMPDIR` for the
/// child). One name, shared by every site that writes or reads it: the
/// headless confined lane and the interactive TUI lane publish it from the
/// SAME value the write fence is built from, and `configure_member` clears it
/// so a member resolves its own rather than inheriting its parent's.
pub const CHILD_TMPDIR_ENV: &str = "NEWT_CHILD_TMPDIR";

/// The shell's configured environment, before command-specific additions.
fn imported_env() -> std::collections::BTreeMap<String, String> {
    let mut map = std::collections::BTreeMap::new();

    // Env passthrough: the confined shell has NO ambient shell variables, so
    // without this brush cannot expand `~` (it resolves `~` from its `HOME` shell
    // var, erroring "HOME not set") and the command silently used a literal
    // `~/…` path — leaving `<cwd>/~/…` debris on disk. Seed a minimal,
    // operator-configurable allow-list from the process env (default HOME+USER+TZ;
    // widened via `[shell] env_passthrough`, published as
    // NEWT_SHELL_ENV_PASSTHROUGH). Each var is set only when present, so nothing
    // is fabricated and the default stays narrow (the confined shell is a trust
    // boundary — a wide passthrough would leak secrets into a sandboxed command).
    for var in shell_env_passthrough() {
        if let Ok(val) = std::env::var(&var) {
            map.insert(var, val);
        }
    }
    // File-sourced import (#1243 Leg 2): the `~/.newt/shell-env/` drop-in dir —
    // deliberate, allowlisted tokens/support vars whose VALUES live in files,
    // never in config.toml or newt's own process env. Merged over the ambient
    // passthrough (explicit operator intent wins); the engine-critical vars
    // (SHELL/VIRTUAL_ENV/PATH) set below still win over a same-named token file.
    if let Some(config_path) = crate::Config::user_config_path() {
        map.extend(crate::shell_env::from_config_dir(&config_path));
    }
    map
}

/// [`venv_env_map`] with the carried pack given.
fn env_map(tools: Option<&std::path::Path>) -> std::collections::BTreeMap<String, String> {
    let mut map = imported_env();
    // The child's temp dir, matching the write fence's scratch root. The brush
    // engine runs `do_not_inherit_env(true)`, so the ambient `TMPDIR` is not
    // inherited: this seam entry is what the child sees. Without it the child's
    // tools fall back to the platform temp dir, which a configured fence may not
    // grant. `NEWT_CHILD_TMPDIR` is published by the headless confined lane
    // and the interactive TUI lane from the SAME value the fence is built from
    // (one owner, no second resolution); unset everywhere else, so other
    // lanes are unchanged.
    if let Ok(tmp) = std::env::var(CHILD_TMPDIR_ENV) {
        if !tmp.trim().is_empty() {
            map.insert("TMPDIR".to_string(), tmp);
        }
    }
    // Model-run git: no ambient config, the hardening overrides, and the
    // agent as author (see `git_hardening::sandbox_git_env`).
    // Resolved per dispatch, so a `/settings` change applies to the next
    // command rather than the next session.
    let identity = crate::AgentIdentity::resolve().unwrap_or_default();
    let (name, email) = identity.sandbox_author();
    map.extend(crate::git_hardening::sandbox_git_env(
        (&name, &email),
        &identity.git.config,
    ));

    // Identify the confined engine so `env` / scripts can tell they're in newt's
    // shell (e.g. `SHELL=safe-subset` / `brush` / `host`), not the login shell.
    map.insert("SHELL".to_string(), shell_engine().as_str().to_string());

    let venv = active_venv();
    let exec_paths = std::env::var("NEWT_EXEC_PATHS").ok();

    // Dirs to prepend to PATH (venv/bin first, then any exec-paths, then the carried
    // tools), the same list venv_cmd_prefix builds.
    if let Some(ref venv) = venv {
        map.insert("VIRTUAL_ENV".to_string(), venv.clone());
    }
    let mut path_dirs = exec_path_dirs(venv.as_deref(), exec_paths.as_deref(), tools);

    // Resolve Apple's real developer tools before the /usr/bin xcrun shims.
    // The shims need ambient per-user caches; direct tools keep workspace-only
    // writes. Explicit venv and operator executable roots retain precedence.
    path_dirs.extend(developer_tools_dir());

    if !path_dirs.is_empty() {
        let prepend = path_dirs.join(":");
        let path = match std::env::var("PATH") {
            Ok(inherited) if !inherited.is_empty() => format!("{prepend}:{inherited}"),
            _ => prepend,
        };
        map.insert("PATH".to_string(), path);
    }

    map
}

/// Apple's real developer tools, when there are any to resolve ahead of the xcrun shims.
#[cfg(target_os = "macos")]
fn developer_tools_dir() -> Option<String> {
    crate::confined_exec::developer_tool_directory()
        .map(|directory| directory.to_string_lossy().into_owned())
}

#[cfg(not(target_os = "macos"))]
fn developer_tools_dir() -> Option<String> {
    None
}

/// The confined-shell env passthrough list: `NEWT_SHELL_ENV_PASSTHROUGH`
/// (colon-separated, published from `[shell] env_passthrough`) or the minimal
/// default (`HOME`, `USER`, `TZ`). Empty names are dropped; empty values survive.
fn shell_env_passthrough() -> Vec<String> {
    match std::env::var("NEWT_SHELL_ENV_PASSTHROUGH") {
        Ok(s) if !s.trim().is_empty() => s
            .split(':')
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .collect(),
        _ => crate::config::shell_env_passthrough_default(),
    }
}

/// Directory operand used by the command tools, including their aliases.
pub(super) fn command_cwd_key(name: &str) -> Option<&'static str> {
    let name = match resolve_tool_alias(name) {
        Some(AliasOutcome::Rewrite(canonical)) => canonical,
        _ => name,
    };
    match name {
        "run_command" | "build_exec" => Some("cwd"),
        "lifecycle" => Some("dir"),
        _ => None,
    }
}

/// Supply the bound task-worktree default (#2780), or the operator's existing
/// shell default, without changing workspace identity or any grant. Display,
/// admission and execution all use this projection. Explicit operands win;
/// a leading cd is subsequently resolved against this default by the shell.
pub(super) fn command_args_with_default_cwd<'a>(
    name: &str,
    args: &'a serde_json::Value,
    workspace: &str,
    default_cwd: Option<&std::path::Path>,
    session: Option<&crate::worktree_adoption::WorktreeSession>,
) -> Result<std::borrow::Cow<'a, serde_json::Value>, String> {
    let Some(key) = command_cwd_key(name) else {
        return Ok(std::borrow::Cow::Borrowed(args));
    };
    if args.get(key).is_some() || !args.is_object() {
        return Ok(std::borrow::Cow::Borrowed(args));
    }
    let task_root = session
        .map(|session| session.task_root(std::path::Path::new(workspace)))
        .transpose()?
        .flatten();
    // Without a task, preserve the existing lifecycle/build defaults.
    let is_shell = name == "run_command"
        || matches!(
            resolve_tool_alias(name),
            Some(AliasOutcome::Rewrite("run_command"))
        );
    let default_cwd = task_root
        .as_deref()
        .or_else(|| is_shell.then_some(default_cwd).flatten());
    let Some(default_cwd) = default_cwd.filter(|cwd| *cwd != std::path::Path::new(workspace))
    else {
        return Ok(std::borrow::Cow::Borrowed(args));
    };
    // #2780: canonical Windows roots have a verbatim prefix that Git may
    // interpret as non-local. Keep binding checks canonical, but pass the
    // equivalent ordinary spelling to children on every command route.
    let cwd = dunce::simplified(default_cwd).to_str().ok_or(
        "error: the command working directory is not valid UTF-8; select a UTF-8 directory",
    )?;
    let mut projected = args.clone();
    projected[key] = serde_json::Value::String(cwd.to_owned());
    Ok(std::borrow::Cow::Owned(projected))
}

/// Build the dispatch args for agent-bridle's confined `shell` tool (#783): the
/// RAW user command (free-form `cmd` mode) plus the venv carried through the
/// structured `env` seam ([`venv_env_map`]). Deliberately NO `export …;` prefix
/// on `cmd` — that is what the confined safe-subset engine refuses on a
/// compound command (the #783 root cause); the env seam sets `VIRTUAL_ENV` /
/// `PATH` on the spawned child instead. The host-bypass (`--yolo`) path keeps
/// the prefix form because it runs on a real `/bin/sh` where `export` works.
/// Resolve an optional model-supplied `cwd` (#1159) against the workspace: a
/// relative dir joins under the workspace root; an absolute one is taken as-is
/// (the confined shell's fs fence rejects any path that escapes the workspace,
/// so this never widens reach). `None` runs at the workspace root, as before.
pub(super) use crate::agentic::routing::resolve_exec_cwd;

/// #2773: cwd availability is an execution precondition, not filesystem
/// authority. Callers still enforce their existing containment policy.
pub(super) fn existing_exec_cwd(
    cwd: &std::path::Path,
) -> Result<std::path::PathBuf, (String, ExecOutcome)> {
    let unavailable = |reason: String| {
        (
            format!(
                "error: working directory {} {reason}; no command ran",
                crate::worktree_adoption::task_path_literal(cwd)
            ),
            ExecOutcome::Unavailable,
        )
    };
    let resolved = cwd.canonicalize().map_err(|error| {
        unavailable(if error.kind() == std::io::ErrorKind::NotFound {
            "does not exist".into()
        } else {
            format!("cannot be resolved: {error}")
        })
    })?;
    if !resolved.is_dir() {
        return Err(unavailable("is not a directory".into()));
    }
    Ok(resolved)
}

/// Split a leading `cd <path> &&` (or `cd <path> ;`) off a `run_command`
/// string so the `cd` — a shell **builtin**, not an executable — never reaches
/// the confined exec layer, which would try to `execvp("cd")` and fail (on
/// macOS: `sandbox-exec: execvp() of 'cd' failed`). The models reliably prefix
/// `cd <workspace> && <real command>` out of habit; folding the `cd` into the
/// command's cwd runs the real command where the model meant, and — as a bonus
/// — the OCAP prompt then names the *real* capability (`git checkout -b …`)
/// instead of the opaque `cd … && git …`.
///
/// Only a SINGLE leading `cd` at the very start is folded (not `cd a && cd b`,
/// and not a `cd` deeper in a pipeline — those are left for the shell engine).
/// Folding happens only when the path is followed by a sequential connective
/// (`&&` / `;`) or end-of-string; an unusual `cd x | y` is left whole.
/// Returns `(cd_path, remainder)`; `remainder` is empty for a bare `cd <path>`.
pub(super) fn split_leading_cd(cmd: &str) -> (Option<String>, String) {
    let rest = match cmd.trim_start().strip_prefix("cd") {
        Some(r) if r.starts_with(char::is_whitespace) => r.trim_start(),
        _ => return (None, cmd.to_string()),
    };
    let (path, after) = parse_cd_path(rest);
    if path.is_empty() {
        return (None, cmd.to_string());
    }
    let after = after.trim_start();
    let remainder = if let Some(r) = after.strip_prefix("&&") {
        r.trim_start().to_string()
    } else if let Some(r) = after.strip_prefix(';') {
        r.trim_start().to_string()
    } else if after.is_empty() {
        String::new()
    } else {
        // `cd <path>` followed by something we don't confidently understand
        // (a pipe, `||`, a redirection) — don't fold; hand the whole string to
        // the engine.
        return (None, cmd.to_string());
    };
    // Folding takes the operand away from the shell before it can expand
    // an unquoted tilde. Resolve it exactly once as a directory operand,
    // never as shell source. Leave other expansions to the shell.
    if rest.starts_with('~') {
        return match home_operand(&path[1..]) {
            Some(dir) => (Some(dir), remainder),
            None => (None, cmd.to_owned()),
        };
    }
    (Some(path), remainder)
}

fn home_operand(suffix: &str) -> Option<String> {
    if !suffix.is_empty() && crate::shell_inspect::literal_shell_word(suffix).ok()? != suffix {
        return None;
    }
    let home = imported_env()
        .remove("HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute());
    super::path_suggest::under_home(suffix, home)
        .ok()?
        .into_os_string()
        .into_string()
        .ok()
}

/// Parse the first path token of a `cd` argument: a single/double-quoted string
/// (returned unquoted) or an unquoted run up to whitespace or a separator. Returns
/// `(path, remainder_after_the_token)`.
fn parse_cd_path(s: &str) -> (String, &str) {
    let first = s.chars().next();
    if let Some(q @ ('"' | '\'')) = first {
        if let Some(end) = s[1..].find(q) {
            return (s[1..=end].to_string(), &s[end + 2..]);
        }
    }
    match s.find(|c: char| c.is_whitespace() || matches!(c, ';' | '&')) {
        Some(i) => (s[..i].to_string(), &s[i..]),
        None => (s.to_string(), ""),
    }
}

/// #2558 (HANDOFF item 2): `cmd f > f` — the shell truncates `f` before the
/// command reads it, destroying the input. Run 6 of the refactor test lost a
/// file this way (`awk … f > f`). Per #2558 ("make the wrong mutation
/// impossible, don't explain it afterwards"), refuse BEFORE any exec: nothing
/// runs, nothing changes. Called once, at the top of [`exec_confined_command`]
/// — the ONE function both the confined lane and the `--yolo` host-bypass
/// lane route through (the branch between them happens INSIDE it), so a
/// single call site covers both **for model-typed shell text**: `run_command`,
/// the routed-build fallback (whose redirect would be `SHELL_META` and never
/// route in the first place), and the justfile-missing fallback. It does
/// NOT cover `run_confined_build_lane`'s `sh -c <joined>` lane
/// (`build_check_argv`, used by `lifecycle action=build` / the #2541
/// escalation): that runs RESOLVED phase commands from `[lifecycle]`/pack
/// config, not the model's own typed text, and is reachable only if the
/// model edits that config — accepted, not "every shell lane".
///
/// "Reads" = a plain operand of any command in the pipeline, or `< f` —
/// narrowed by two rules (#2560 round 2) so a harmless first instinct is not
/// refused: a [`NON_READING_COMMANDS`] stage (`echo`, `printf`, …) adds no
/// reads at all, and a [`SUBCOMMAND_DISPATCHERS`] stage's FIRST operand (the
/// verb — `build`, `diff`, `test`) is skipped, so `cargo build > build` and
/// `git diff > diff` run. "Writes" = the target of `>`, `>|`, or `>>`
/// (append is unsafe too, for a command that streams) — PLUS every non-flag
/// operand of a `tee` stage, which opens each with `O_TRUNC` at startup
/// regardless of any redirect (`sort f | tee f`). Paths are resolved against
/// `cwd` via [`resolve_exec_cwd`] — the SAME #2551 resolution
/// `run_command`/`lifecycle` already use, not a second one — then
/// lexically normalized (`newt_policy::caveats::lexically_normalize`) so `cat ./f
/// > f` compares equal to `cat f > f`.
///
/// Deliberately NOT a shell parser: a single pipeline of plain tokens, with
/// minimal single/double-quote handling so `sed 's/a/b/' f > f` still reads
/// as `sed`, `f`, `>`, `f`. A token touched by an expansion/glob character
/// (`$` `` ` `` `*` `?` `[` `~`) or an unterminated quote is OPAQUE: it is
/// never treated as a read OR a write target, so an ambiguous form is left
/// exactly as today (never refused, never silently trusted as "different
/// file") rather than risk a false refusal. `&&` / `;` / `||` start a fresh
/// pipeline scope (each side of `f > f.tmp && mv f.tmp f` is checked on its
/// own, so that rewrite is never refused); `|` keeps the same scope (a later
/// stage's write can still collide with an earlier stage's read).
///
/// **Stated limits (#2560 round 2 review) — miss, but no worse than today:**
/// - **Subshells and brace groups**: `(cat f) > f` / `{ cat f; } > f` — `(cat`
///   becomes an opaque-free but wrong "command word", and the brace form
///   splits its own scope at `;`. Out of scope for a single-pipeline parser.
/// - **`dd if=f of=f`**: no redirect operator at all; `of=` truncates unless
///   `conv=notrunc`. Not special-cased — rare for this model.
/// - **Symlinks**: `cat link > f` where `link` points at `f` is lexical-only
///   and invisible here by design (the brief asked for no canonicalization;
///   canonicalizing would also require the path to already exist).
/// - **No general flag-skipping**: only `tee`'s operands and a subcommand
///   dispatcher's first operand are narrowed. A plain `-name`-style flag
///   elsewhere is still a "read" candidate (harmless unless it coincidentally
///   equals the write target, which the review judged not worth chasing).
pub(super) fn same_file_redirect_refusal(cmd: &str, cwd: &str) -> Option<String> {
    if let Some(refusal) = failed_backup_redirect(cmd, cwd) {
        return Some(refusal);
    }
    let tokens = tokenize(cmd);
    let mut start = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        if matches!(tok, RedirectToken::Sep) {
            if let Some(msg) = check_pipeline_redirects(&tokens[start..idx], cmd, cwd) {
                return Some(msg);
            }
            start = idx + 1;
        }
    }
    check_pipeline_redirects(&tokens[start..], cmd, cwd)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RedirectOp {
    In,
    Out,
    OutAppend,
    OutClobber,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RedirectToken {
    /// Dequoted text, and whether it touched an expansion/glob character or
    /// an unterminated quote (opaque — never a read or write candidate).
    Word(String, bool),
    Redirect(RedirectOp),
    /// `|` — a new stage of the SAME pipeline scope.
    Pipe,
    /// `&&` / `;` / `||` — starts a fresh pipeline scope.
    Sep,
}

/// Characters that mean "this word may not literally be the path it looks
/// like" — a glob, a variable, a command substitution, or a bare `~`. Also
/// applied to a word's DEQUOTED content, so a single-quoted `'*.rs'` (still
/// meant as a real glob) stays opaque too.
const AMBIGUOUS_CHARS: [char; 6] = ['$', '`', '*', '?', '[', '~'];

fn tokenize(cmd: &str) -> Vec<RedirectToken> {
    let chars: Vec<char> = cmd.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '&' && chars.get(i + 1) == Some(&'&') {
            out.push(RedirectToken::Sep);
            i += 2;
            continue;
        }
        if c == '|' && chars.get(i + 1) == Some(&'|') {
            out.push(RedirectToken::Sep);
            i += 2;
            continue;
        }
        if c == ';' {
            out.push(RedirectToken::Sep);
            i += 1;
            continue;
        }
        if c == '|' {
            out.push(RedirectToken::Pipe);
            i += 1;
            continue;
        }
        if c == '>' && chars.get(i + 1) == Some(&'>') {
            out.push(RedirectToken::Redirect(RedirectOp::OutAppend));
            i += 2;
            continue;
        }
        if c == '>' && chars.get(i + 1) == Some(&'|') {
            out.push(RedirectToken::Redirect(RedirectOp::OutClobber));
            i += 2;
            continue;
        }
        if c == '>' {
            out.push(RedirectToken::Redirect(RedirectOp::Out));
            i += 1;
            continue;
        }
        if c == '<' {
            out.push(RedirectToken::Redirect(RedirectOp::In));
            i += 1;
            continue;
        }
        let (word, opaque, consumed) = read_word(&chars[i..]);
        out.push(RedirectToken::Word(word, opaque));
        i += consumed.max(1);
    }
    out
}

/// Read one word starting at `chars[0]` (guaranteed to be a non-whitespace,
/// non-operator char by [`tokenize`]'s dispatch). Stops at whitespace or an
/// operator-starting char; single/double-quoted spans are dequoted inline
/// (their content still checked for [`AMBIGUOUS_CHARS`]). An unterminated
/// quote consumes the rest of the string and marks the word opaque.
fn read_word(chars: &[char]) -> (String, bool, usize) {
    let mut text = String::new();
    let mut opaque = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() || matches!(c, '>' | '<' | '|' | '&' | ';') {
            break;
        }
        match c {
            '\'' | '"' => {
                let quote = c;
                let mut j = i + 1;
                let mut closed = false;
                while j < chars.len() {
                    if chars[j] == quote {
                        closed = true;
                        break;
                    }
                    j += 1;
                }
                if !closed {
                    opaque = true;
                    text.extend(&chars[i..]);
                    i = chars.len();
                    break;
                }
                text.extend(&chars[i + 1..j]);
                i = j + 1;
            }
            _ if AMBIGUOUS_CHARS.contains(&c) => {
                opaque = true;
                text.push(c);
                i += 1;
            }
            _ => {
                text.push(c);
                i += 1;
            }
        }
    }
    (text, opaque, i)
}

/// One pipeline scope (already split on `&&`/`;`/`||`): collect every read
/// (a non-command-name plain operand, or an `< f` target) and every write
/// (`>`/`>|`/`>>` target), resolve each against `cwd`, and refuse if any
/// write path matches any read path.
/// #2560 round 2 "smallest narrowing": commands that never read a file
/// argument at all — refusing `echo f > f` costs the model's harmless first
/// instinct (#2558 test 1) for zero safety, since `echo` cannot truncate
/// anything it "reads". A stage whose command word is one of these adds NONE
/// of its operands to `reads`.
const NON_READING_COMMANDS: [&str; 5] = ["echo", "printf", "true", "false", ":"];

/// Subcommand DISPATCHERS: their first operand is a verb (`build`, `diff`,
/// `test`), never a path, so `cargo build > build` / `git diff > diff` must
/// not refuse on a coincidental name match. Only the FIRST operand is
/// skipped — a later plain operand (`git diff HEAD~1 file.rs > file.rs`)
/// still counts normally.
const SUBCOMMAND_DISPATCHERS: [&str; 6] = ["cargo", "git", "just", "make", "npm", "go"];

fn check_pipeline_redirects(tokens: &[RedirectToken], cmd: &str, cwd: &str) -> Option<String> {
    let mut reads: Vec<String> = Vec::new();
    let mut writes: Vec<String> = Vec::new();
    let mut at_stage_start = true;
    // The current stage's command word, and how many operands of THIS stage
    // have been seen so far — both reset on `Pipe`, never carried across
    // stages, so the narrowing rules below are per-command, not per-pipeline.
    let mut stage_command: Option<&str> = None;
    let mut operand_index = 0usize;
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            RedirectToken::Pipe => {
                at_stage_start = true;
                stage_command = None;
                operand_index = 0;
                i += 1;
            }
            RedirectToken::Sep => unreachable!("pipelines are pre-split on Sep"),
            RedirectToken::Redirect(op) => {
                at_stage_start = false;
                if let Some(RedirectToken::Word(text, false)) = tokens.get(i + 1) {
                    match op {
                        RedirectOp::In => reads.push(text.clone()),
                        RedirectOp::Out | RedirectOp::OutAppend | RedirectOp::OutClobber => {
                            writes.push(text.clone());
                        }
                    }
                    i += 2;
                } else {
                    // Missing or opaque target: never attributed either way.
                    i += 1;
                }
            }
            RedirectToken::Word(text, opaque) => {
                if at_stage_start {
                    stage_command = Some(text.as_str());
                    at_stage_start = false;
                } else if stage_command == Some("tee") {
                    // #2560 round 2: `tee` opens EVERY non-flag operand with
                    // O_TRUNC at startup — `sort f | tee f` is exactly as
                    // destructive as `sort f > f`, so its operands are
                    // WRITES, not reads. `-a` (append) is a flag, not a
                    // path — skipped like any flag — and still refused,
                    // same as `>>`: append is unsafe for a tool that streams.
                    if !opaque && !text.starts_with('-') {
                        writes.push(text.clone());
                    }
                    operand_index += 1;
                } else {
                    let non_reading =
                        stage_command.is_some_and(|c| NON_READING_COMMANDS.contains(&c));
                    let subcommand_slot = operand_index == 0
                        && stage_command.is_some_and(|c| SUBCOMMAND_DISPATCHERS.contains(&c));
                    if !opaque && !non_reading && !subcommand_slot {
                        reads.push(text.clone());
                    }
                    operand_index += 1;
                }
                i += 1;
            }
        }
    }
    // #2560 round 2: `resolve_exec_cwd` joins but does not normalize, so a
    // lexical spelling difference (`cat ./f > f`) missed the guard entirely
    // — `ws/./f` != `ws/f` by string equality. `lexically_normalize` (the
    // same normalizer `caveats::permits_path` already uses for containment)
    // collapses `.`/`..` components on BOTH sides before comparing.
    let normalized = |token: &str| {
        newt_policy::caveats::lexically_normalize(&resolve_exec_cwd(cwd, Some(token)))
    };
    // Empty operands and tokenizer placeholders do not name files. In
    // particular, an unsupported descriptor operation must not become cwd
    // through resolve_exec_cwd(None/empty) and collide with a real `.` operand.
    writes
        .iter()
        .filter(|path| !path.is_empty())
        .find_map(|write| {
            let write_path = normalized(write);
            reads
                .iter()
                .any(|read| !read.is_empty() && normalized(read) == write_path)
                .then(|| {
                    format!(
                        "error: refusing to run this command — it reads '{write}' and \
                     also redirects output to '{write}' in the same pipeline. The \
                     shell truncates '{write}' before the command finishes reading \
                     it, destroying the input. Write to a new name and move it into \
                     place instead (e.g. `awk … f > f.tmp && mv f.tmp f`).\n\
                     Refused command: {cmd}"
                    )
                })
        })
}

/// A literal backup immediately followed by an overwrite must succeed before
/// the shell opens the source for writing. Brush owns the command boundaries:
/// comments, quoted text, and here-document payloads do not create commands.
fn failed_backup_redirect(cmd: &str, cwd: &str) -> Option<String> {
    use crate::shell_inspect::static_shell_word;
    use brush_parser::ast::{
        Command, CommandPrefixOrSuffixItem as Item, IoFileRedirectKind as Kind,
        IoFileRedirectTarget::Filename, IoRedirect, PipelineOperator,
    };

    if !cmd.contains("cp")
        || !cmd.contains('>')
        || cmd.len() > crate::shell_inspect::MAX_SOURCE_BYTES
    {
        return None;
    }
    let options = brush_parser::ParserOptions::default();
    let program = brush_parser::Parser::new(std::io::Cursor::new(cmd.as_bytes()), &options)
        .parse_program()
        .ok()?;
    let path =
        |name: &str| newt_policy::caveats::lexically_normalize(&resolve_exec_cwd(cwd, Some(name)));
    let source_of_backup = |pipeline: &brush_parser::ast::Pipeline| {
        let [Command::Simple(command)] = pipeline.seq.as_slice() else {
            return None;
        };
        let cp = static_shell_word(command.word_or_name.as_ref()?, &options).ok()?;
        if std::path::Path::new(&cp).file_name()? != "cp" || pipeline.bang {
            return None;
        }
        let [Item::Word(source), Item::Word(_)] = command.suffix.as_ref()?.0.as_slice() else {
            return None;
        };
        static_shell_word(source, &options)
            .ok()
            .filter(|s| !s.is_empty() && !s.starts_with('-'))
            .map(|s| path(&s))
    };
    let output_path = |item: &Item| {
        let Item::IoRedirect(
            IoRedirect::File(_, Kind::Write | Kind::Clobber | Kind::Append, Filename(target))
            | IoRedirect::OutputAndError(target, _),
        ) = item
        else {
            return None;
        };
        static_shell_word(target, &options)
            .ok()
            .filter(|s| !s.is_empty())
    };
    let mut previous_source = None;
    for list in program.complete_commands.iter().flat_map(|list| &list.0) {
        for (index, (operator, pipeline)) in list.0.iter().enumerate() {
            let prior = std::mem::replace(&mut previous_source, source_of_backup(pipeline));
            let Some(source) = prior.filter(|_| index == 0 || operator == PipelineOperator::Or)
            else {
                continue;
            };
            for stage in &pipeline.seq {
                let Command::Simple(command) = stage else {
                    continue;
                };
                let prefix = command.prefix.iter().flat_map(|prefix| &prefix.0);
                let suffix = command.suffix.iter().flat_map(|suffix| &suffix.0);
                if let Some(target) = prefix
                    .chain(suffix)
                    .filter_map(output_path)
                    .find(|t| path(t) == source)
                {
                    return Some(format!("error: '{target}' can be overwritten after its backup fails. Connect the copy to the overwrite with &&."));
                }
            }
        }
    }
    None
}

#[cfg(any(test, feature = "confine"))]
pub(super) fn confined_dispatch_args(
    cmd: &str,
    cwd: &str,
    caveats: &newt_policy::caveats::Caveats,
) -> serde_json::Value {
    #[cfg(test)]
    if super::command_probe::with_io(|_| ()).is_some() {
        return serde_json::json!({"cmd": cmd, "cwd": cwd, "env": {}});
    }
    confined_dispatch_args_with(
        cmd,
        cwd,
        confined_tools(carried_tools_dir(), caveats).as_deref(),
    )
}

/// The carried pack, but only while this session's exec grants name it: an unpinned pack
/// ahead of the host's `PATH` would shadow a tool the kernel lets run with one it refuses.
#[cfg(any(test, feature = "confine"))]
pub(super) fn confined_tools(
    pack: Option<std::path::PathBuf>,
    caveats: &newt_policy::caveats::Caveats,
) -> Option<std::path::PathBuf> {
    pack.filter(|dir| crate::exec_grants::pack_is_granted(dir, &caveats.exec))
}

/// [`confined_dispatch_args`] with the carried pack decided by the caller.
#[cfg(any(test, feature = "confine"))]
pub(super) fn confined_dispatch_args_with(
    cmd: &str,
    cwd: &str,
    tools: Option<&std::path::Path>,
) -> serde_json::Value {
    serde_json::json!({
        "cmd": cmd,
        "cwd": cwd,
        "env": env_map(tools),
    })
}

/// Execution route shared by admission, child construction and catalog guidance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShellRoute {
    Cmd,
    AmbientBrush,
    BashSh,
    /// Confined execution, or Unavailable when the backend is not compiled.
    Bridled(crate::ShellEngine),
}

/// Keep command-specific clamps in this decision, rather than inferring the
/// shell from the session's OCAP switch alone. A broker always needs Brush.
/// Backend absence never grants a bypass: the Bridled route then refuses.
#[allow(clippy::too_many_arguments)]
pub(super) fn select_shell_route(
    bypass_enabled: bool,
    has_broker: bool,
    has_lease: bool,
    floor_permits: bool,
    windows: bool,
    windows_cmd: bool,
    runner_available: bool,
    engine: crate::ShellEngine,
) -> ShellRoute {
    if bypass_enabled && !has_broker && !has_lease && floor_permits {
        if windows {
            if windows_cmd || !runner_available {
                ShellRoute::Cmd
            } else {
                ShellRoute::AmbientBrush
            }
        } else {
            ShellRoute::BashSh
        }
    } else {
        ShellRoute::Bridled(if has_broker {
            crate::ShellEngine::Brush
        } else {
            engine
        })
    }
}

fn missing_runner_notice(
    route: ShellRoute,
    opted_out: bool,
    shown: &std::sync::atomic::AtomicBool,
) -> Option<&'static str> {
    (route == ShellRoute::Cmd
        && !opted_out
        && !shown.swap(true, std::sync::atomic::Ordering::Relaxed))
    .then_some("carried brush not installed; using cmd")
}

impl ShellRoute {
    pub(super) fn sentence(self) -> &'static str {
        match self {
            Self::Cmd => "Commands run under cmd.exe /C: chain with &&; POSIX ; and $? are not supported. run_command already returns the exit status — do not echo it.",
            Self::AmbientBrush | Self::BashSh | Self::Bridled(_) => "Commands use POSIX shell syntax; the selected engine may restrict shell constructs.",
        }
    }
}

/// Capture the session-default route. Brokers, leases and exec floors are
/// command-specific: execution re-evaluates them before dispatch.
pub fn run_command_dialect_sentence() -> &'static str {
    session_default_route().sentence()
}

/// The route `run_command` takes by default in this session (no broker, no lease, no exec
/// floor): the one decision the dialect guidance and the `--ambient` banner both read, the
/// same `select_shell_route` dispatch calls per command.
fn session_default_route() -> ShellRoute {
    select_shell_route(
        ocap_disabled(),
        false,
        false,
        true,
        cfg!(windows),
        crate::config::windows_cmd_enabled(),
        crate::ambient_brush::installed(),
        shell_engine(),
    )
}

/// What `run_command` actually runs under the ambient posture on this platform, for the
/// session banner. Derived from the same route dispatch selects, so Windows names the
/// Brush/cmd shell that runs rather than a unix `/bin/sh`.
pub fn ambient_interpreter_description(shell: &crate::ambient_shell::AmbientShell) -> String {
    interpreter_for(session_default_route(), shell)
}

pub(super) fn interpreter_for(
    route: ShellRoute,
    shell: &crate::ambient_shell::AmbientShell,
) -> String {
    use crate::ambient_shell::AmbientShell;
    match route {
        ShellRoute::BashSh => match shell {
            AmbientShell::Login { .. } => format!("your {}", shell.describe()),
            AmbientShell::Fallback { .. } => shell.describe(),
        },
        ShellRoute::AmbientBrush => {
            "the carried Brush shell (the login shell is unix-only; it keeps your full environment)"
                .to_string()
        }
        ShellRoute::Cmd => {
            "cmd.exe /C (the login shell is unix-only; it keeps your full environment)".to_string()
        }
        ShellRoute::Bridled(_) => {
            "the confined shell (the host shell, and so your login shell, applies only where the exec floor permits)"
                .to_string()
        }
    }
}

/// Pure session-default guidance with injected platform/authority and an installed runner.
pub fn shell_dialect_sentence(host_bypass: bool, windows: bool) -> &'static str {
    select_shell_route(
        host_bypass,
        false,
        false,
        true,
        windows,
        false,
        true,
        crate::ShellEngine::SafeSubset,
    )
    .sentence()
}

/// The shell engine selected for this dispatch (ADR 0005 D2 seam). An explicit
/// `[shell] engine` / `--shell-engine` choice is published by the CLI through
/// `NEWT_SHELL_ENGINE`, so deep `run_command` dispatch reads it without threading
/// it through every signature. Full-access sessions retain their platform
/// default; otherwise the confined default is resolved below from the current L3
/// fence state rather than cached at startup.
pub(super) fn shell_engine() -> crate::ShellEngine {
    if let Some(engine) = std::env::var("NEWT_SHELL_ENGINE")
        .ok()
        .and_then(|s| s.parse::<crate::ShellEngine>().ok())
    {
        return engine;
    }
    // No engine was published (e.g. a non-CLI entry point that set
    // NEWT_FULL_ACCESS directly). Honor the same supported default as the CLI:
    // host on Linux/macOS, safe-subset where the worker is unavailable.
    if full_access_requested() {
        return crate::full_access_default_engine();
    }
    // #1243 Leg 1: the CONFINED default is L3-gated and resolved HERE, per
    // dispatch — `dispatch_bridled_shell()` calls this on every run_command, so the
    // fence state is re-checked at exec time and never cached at startup (the
    // agent-bridle #239 TLA+ TOCTOU obligation). Brush when a kernel fence
    // enforces on this host; safe-subset's structural refusal otherwise.
    crate::confined_default_engine(crate::ocap_l3_backend().1)
}

/// agent-bridle's tool registry holding the `"shell"` tool alone, bound to the
/// selected engine (the ADR 0005 D2 seam: `safe-subset` / `host` / `brush` all
/// honor the same `Tool` contract under the `"shell"` name). `web_fetch` is
/// `crate::web_fetch` (#3160). Unlike `agent_bridle::registry()`, the engine is
/// the selected one, so `[shell] engine = "host"` (or `--full-access`) routes
/// `run_command` to the full-grammar, kernel-jailed sandbox-host engine instead
/// of the safe subset.
#[cfg(feature = "confine")]
fn bridle_registry(
    engine: crate::ShellEngine,
    ShellFence {
        policy,
        private_scratch,
        build_profile,
    }: ShellFence,
    live: Option<std::sync::Arc<LiveOutputRelay>>,
    wall: std::time::Duration,
    held_read_roots: Vec<agent_bridle::HeldReadRoot>,
    execution_lease: Option<std::sync::Arc<dyn Send + Sync>>,
    command_broker: Option<std::sync::Arc<dyn agent_bridle_tool_shell::CommandBroker>>,
) -> agent_bridle::Registry {
    use std::sync::Arc;
    #[cfg(test)]
    let _ = (&command_broker, &private_scratch, &build_profile);
    let shell: Arc<dyn agent_bridle::Tool> = match engine {
        crate::ShellEngine::SafeSubset => {
            // F20: the wall rides on the limits — see `shell_limits`.
            let mut tool = agent_bridle::ShellTool::with_config(shell_limits(wall))
                .with_git_commit_guard()
                .with_sandbox_policy(policy.clone())
                .with_held_read_roots(held_read_roots.clone());
            if let Some(lease) = execution_lease {
                tool = tool.with_execution_lease(lease);
            }
            if let Some(observer) = live.clone() {
                tool = tool.with_output_observer(observer);
            }
            Arc::new(tool)
        }
        crate::ShellEngine::Host => {
            let mut tool = agent_bridle::HostShellTool::new()
                .with_timeout(wall)
                .sandbox_policy(Arc::new(policy.clone()))
                .with_held_read_roots(held_read_roots.clone());
            if let Some(lease) = execution_lease {
                tool = tool.with_execution_lease(lease);
            }
            if let Some(observer) = live.clone() {
                tool = tool.with_output_observer(observer);
            }
            Arc::new(tool)
        }
        crate::ShellEngine::Brush => {
            // Cargo's library-test harness is not the `newt` executable and
            // therefore cannot service bridle's worker re-exec handshake
            // (`--agent-bridle-worker brush`). Keep unit tests on the same
            // confined Tool contract without attempting to re-exec the test
            // harness; the real binary path remains Brush unchanged.
            #[cfg(test)]
            let shell = {
                let mut tool = agent_bridle::ShellTool::with_config(shell_limits(wall))
                    .with_git_commit_guard()
                    .with_sandbox_policy(policy.clone())
                    .with_held_read_roots(held_read_roots.clone());
                if let Some(lease) = execution_lease {
                    tool = tool.with_execution_lease(lease);
                }
                if let Some(observer) = live {
                    tool = tool.with_output_observer(observer);
                }
                Arc::new(tool) as Arc<dyn agent_bridle::Tool>
            };
            #[cfg(not(test))]
            let shell = {
                // Brush runs in an authenticated worker with static command/file
                // policies. Unsupported targets refuse rather than bypassing its
                // private transport; startup checks that capability.
                let mut tool = agent_bridle::BrushShellTool::new()
                    .with_git_commit_guard()
                    .with_private_build_scratch(private_scratch)
                    .with_max_output_bytes(shell_limits(wall).max_output_bytes)
                    .expect("shared shell output limit fits Brush protocol bounds")
                    .with_timeout(wall)
                    .with_sandbox_policy(Arc::new(policy.clone()))
                    .with_held_read_roots(held_read_roots.clone());
                if let Some(lease) = execution_lease {
                    tool = tool.with_execution_lease(lease);
                }
                if let Some(profile) = build_profile {
                    tool = tool.with_build_profile(profile);
                }
                if let Some(broker) = command_broker {
                    tool = tool.with_command_broker(broker);
                }
                // An absolute `/usr/bin/git` is Apple's locator stub, which cannot
                // reach its toolchain inside the fence (#3156): start the real tool
                // from the host's own developer directory instead.
                #[cfg(target_os = "macos")]
                if let Some(tools) = crate::confined_exec::developer_tool_directory() {
                    tool = tool.with_launcher_image_dir(tools);
                }
                if let Some(observer) = live {
                    tool = tool.with_output_observer(observer);
                }
                Arc::new(tool) as Arc<dyn agent_bridle::Tool>
            };
            shell
        }
    };
    agent_bridle::Registry::builder()
        .generation(crate::session_generation::current())
        .tool(shell)
        .build()
}

/// #1176: should an about-to-run command be shadow-recorded? Exactly when it
/// runs UNCONFINED — via either of the two unconfined routes:
/// - `host_bypass` — the `--yolo`/`--disable-ocap` host-shell bypass, or
/// - `full_access` — a `--full-access` session, whose caveats are
///   `Caveats::top()`, so the confined bridle dispatch runs effectively
///   unconfined and would otherwise learn nothing.
///
/// A genuinely confined session (`host_bypass == false` and no full-access) is
/// NOT recorded: its leash is real, so there is no shadow to catch. Pure over
/// the two booleans so the gating is unit-tested without a live shell. Before
/// #1176's full-access parity, only the host-bypass arm recorded — a bare
/// `--full-access` run armed the recorder yet never wrote.
pub(super) fn shadow_records(host_bypass: bool, full_access: bool) -> bool {
    host_bypass || full_access
}

/// Does the caller's effective exec FLOOR permit running `cmd` on the
/// UNCONFINED host shell?
///
/// `None` means the caller found no effective exec floor after composing the
/// session, posture, mode, and persona constraints. The floor therefore
/// imposes nothing and the `--disable-ocap` bypass behaves as it did pre-#307.
///
/// `Some(scope)` ⇒ the bypass may proceed ONLY for a single, simple command
/// whose program (leading token) the scope authorizes. This is deliberately
/// conservative on TWO counts, because the host shell runs `cmd` verbatim with
/// no per-spawn interceptor:
///
/// 1. A **compound** command (containing a shell metacharacter that could chain
///    another program — `&&`, `||`, `;`, `|`, `` ` ``, `$(`, newline, `&`, `>`,
///    `<`) is NOT allowed to bypass. `echo ok && rm -rf /` would otherwise
///    smuggle `rm` past an `echo` grant. It falls through to the confined
///    shell, which gates every spawn.
/// 2. Only the leading token is matched, so a bare allow-listed program runs;
///    anything else is denied.
///
/// The denied command isn't refused outright — it falls to the confined-shell
/// path, which enforces the already-composed effective `caveats`. Every active
/// exec floor therefore keeps its ceiling even under `--yolo`.
pub(super) fn exec_floor_permits(
    floor: Option<&newt_policy::caveats::Scope<String>>,
    cmd: &str,
) -> bool {
    use newt_policy::caveats::ScopeExt as _;
    let Some(scope) = floor else {
        return true; // no effective exec floor ⇒ bypass unchanged
    };
    // Conservative: any shell control/redirection metacharacter that could
    // introduce a second program defeats leading-token matching, so refuse the
    // bypass and let the confined shell gate each spawn.
    const SHELL_META: &[char] = &['&', '|', ';', '`', '$', '\n', '>', '<', '(', ')'];
    if cmd.contains(SHELL_META) {
        return false;
    }
    match cmd.split_ascii_whitespace().next() {
        // An empty command runs nothing; let it through to the normal path.
        None => true,
        Some(prog) => scope.permits(&prog.to_string()),
    }
}

/// INTERIM (#297): run `cmd` on the PLAIN host shell — no leash, no
/// interceptor, no sandbox — and wrap the outcome in an envelope structurally
/// identical to the confined shell's (`{ exit_code, stdout, stderr,
/// sandbox_kind }`, with `denied` / `denials` omitted exactly as the bridle
/// envelope omits them when nothing was denied). [`envelope_denied`] and
/// [`shell_envelope_output`] — and therefore the loop's truncation / denial /
/// exit-code handling — apply to it unchanged.
///
/// A spawn failure surfaces as `Err`, which the caller formats as the same
/// `error: …` string a bridle dispatch failure produces.
/// Run `cmd` through the SAME confined-shell path the `run_command` tool uses —
/// the venv env seam, the `--disable-ocap` host bypass under the #307 exec
/// floor, the agent-bridle confined shell, and the #263 permission-gate re-ask —
/// and render the envelope. Shared by the `run_command` and `lifecycle` (#891)
/// arms so both honor **identical** exec caveats; the central presenter owns
/// the tool-call and completed-result block.
#[cfg(all(test, any(not(windows), feature = "windows-appcontainer")))]
#[cfg(feature = "confine")]
pub(super) async fn dispatch_bridled_shell(
    args: serde_json::Value,
    caveats: &newt_policy::caveats::Caveats,
    sink: Option<std::sync::Arc<dyn crate::agentic::LiveOutput>>,
) -> agent_bridle::ToolResult<serde_json::Value> {
    let wall = command_wall(
        args.get("cmd")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
        args.get("timeout_secs").and_then(serde_json::Value::as_u64),
        Default::default(),
    );
    dispatch_bridled_shell_with_floor(
        args,
        caveats,
        sink,
        None,
        None,
        None,
        Vec::new(),
        wall,
        None,
    )
    .await
}

#[cfg(feature = "confine")]
pub(super) struct ShellFence {
    policy: agent_bridle::SandboxPolicy,
    private_scratch: Vec<std::path::PathBuf>,
    build_profile: Option<agent_bridle_tool_shell::BuildProfile>,
}

#[cfg(feature = "confine")]
impl ShellFence {
    fn ordinary() -> Self {
        Self {
            policy: crate::confined_exec::runtime_sandbox_policy(),
            private_scratch: Vec::new(),
            build_profile: None,
        }
    }
}

#[cfg(feature = "confine")]
fn spawn_profile(
    ordinary: &crate::Caveats,
    environment: &std::collections::BTreeMap<String, String>,
) -> agent_bridle::ToolResult<agent_bridle_tool_shell::BuildProfile> {
    use crate::confined_exec::{BUILD_ENV_PINS, BUILD_TOOL_EXEC};
    let path = environment
        .get("PATH")
        .ok_or_else(|| agent_bridle::ToolError::denied("build search path is missing"))?;
    // Never resolve a relative search entry against the project. Retain
    // the selected file name as well as its target for rustup shims.
    let resolve = |prog: &&str| {
        std::env::split_paths(path)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(prog))
            .find(|file| file.is_file())
    };
    agent_bridle_tool_shell::BuildProfile::new(
        dispatch_caveats_for_command(ordinary),
        BUILD_TOOL_EXEC.iter().filter_map(resolve),
        environment.clone(),
        BUILD_ENV_PINS,
    )?
    .with_launchers(["nice", "timeout"].iter().filter_map(resolve))
}

/// A prepared build keeps the native build executor's strength floor while
/// the same shell engine evaluates the original source and pipelines once.
#[cfg(feature = "confine")]
pub(super) async fn dispatch_bridled_build_shell(
    source: &str,
    cwd: &std::path::Path,
    request: &crate::confined_exec::ExecRequest,
    ordinary: Option<&crate::Caveats>,
    sink: Option<std::sync::Arc<dyn crate::agentic::LiveOutput>>,
    command_broker: Option<std::sync::Arc<dyn agent_bridle_tool_shell::CommandBroker>>,
    wall: std::time::Duration,
) -> agent_bridle::ToolResult<serde_json::Value> {
    // Admission precedes scratch creation. The worker owns the lease through
    // cancellation so scratch survives until all hook/build descendants exit.
    request
        .require_toolchain_admission()
        .map_err(|e| agent_bridle::ToolError::Other(anyhow::anyhow!("{e}")))?;
    let scratch = request.prepare_scratch().map_err(|error| {
        agent_bridle::ToolError::Other(anyhow::anyhow!("build scratch: {error}"))
    })?;
    let private_scratch = request.private_build_scratch(&scratch);
    let spawn_caveats = request.spawn_caveats(&private_scratch);
    let environment: std::collections::BTreeMap<_, _> =
        request.env_grants().iter().cloned().collect();
    let build_profile = ordinary
        .map(|c| spawn_profile(c, &environment))
        .transpose()?;
    let args = serde_json::json!({"cmd": source, "cwd": cwd, "env": environment});
    // A build's outer exec axis is unrestricted. Only the ordinary
    // stages inside this worker have an exec allow-list. Require the
    // ordinary intercepted exec floor there, keeping kernel filesystem
    // and network enforcement for every stage. A restricted outer
    // grant keeps its existing stronger requirement.
    let floor = if build_profile.is_some()
        && matches!(spawn_caveats.exec, newt_policy::caveats::Scope::All)
    {
        agent_bridle::EnforcementFloor::CONFINED
    } else {
        agent_bridle::EnforcementFloor::from_scalar(agent_bridle::AxisEnforcement::Kernel)
    };
    let mut envelope = dispatch_bridled_shell_with_floor(
        args,
        &spawn_caveats,
        sink,
        Some(floor),
        Some(std::sync::Arc::new(scratch)),
        command_broker,
        request.build_held_read_roots(),
        wall,
        Some(ShellFence {
            policy: crate::confined_exec::sandbox_policy::build_sandbox_policy(
                &request.caveats().net,
            ),
            private_scratch,
            build_profile,
        }),
    )
    .await?;
    envelope["toolchains"] =
        serde_json::to_value(request.toolchains()).map_err(anyhow::Error::from)?;
    Ok(envelope)
}

#[allow(clippy::too_many_arguments)]
#[cfg(feature = "confine")]
pub(super) async fn dispatch_bridled_shell_with_floor(
    mut args: serde_json::Value,
    caveats: &newt_policy::caveats::Caveats,
    sink: Option<std::sync::Arc<dyn crate::agentic::LiveOutput>>,
    strength_floor: Option<agent_bridle::EnforcementFloor>,
    execution_lease: Option<std::sync::Arc<dyn Send + Sync>>,
    command_broker: Option<std::sync::Arc<dyn agent_bridle_tool_shell::CommandBroker>>,
    held_read_roots: Vec<agent_bridle::HeldReadRoot>,
    wall: std::time::Duration,
    sandbox_policy: Option<ShellFence>,
) -> agent_bridle::ToolResult<serde_json::Value> {
    if let Some(denied) = descendant_exec_denial(
        args.get("cmd")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
        caveats,
        host_path_lookup,
    ) {
        return Ok(denied);
    }
    #[cfg(test)]
    if let Some(envelope) =
        super::command_probe::with_io(|probe| super::command_probe::Probe::ran(&probe.confined))
    {
        return Ok(envelope);
    }
    let mut live = LiveOutputSession::start(sink);
    // NOTE (cross-platform review, `unconfined-fallback-on-missing-backend`):
    // run_command dispatches at the DEFAULT (Advisory) strength floor. On a
    // supported platform whose native backend is present (Linux+Landlock,
    // macOS+Seatbelt, Windows+AppContainer) the fs/net fence is kernel-enforced,
    // so this is confined. But where a RESTRICTED fs/net axis has NO native
    // backend at runtime (`best_available_sandbox` = advisory `NoopSandbox`) this
    // route runs ADVISORY (host) rather than refusing — the ConstrainedExecutor
    // callers fail closed there (Kernel floor). A blanket Kernel floor here is
    // WRONG: run_command legitimately restricts `exec`, which Landlock enforces
    // only as `interceptor` (the exec-behavior-bound BOUNDED residual), so a
    // blanket Kernel floor would refuse every exec-restricted command even on
    // Landlock. The correct fix is a PER-AXIS floor at the bridle boundary
    // (fs/net = Kernel, exec = Interceptor-OK); tracked as an ACTIVE deviation.
    // An ordinary shell never acquires toolchain reads from its source.
    // Prepared builds have already admitted the calibrated outer fence.
    let dispatch_caveats = if strength_floor.is_some() {
        caveats.clone()
    } else {
        dispatch_caveats_for_command(caveats)
    };
    let ShellRoute::Bridled(engine) = select_shell_route(
        false,
        command_broker.is_some(),
        execution_lease.is_some(),
        true,
        cfg!(windows),
        crate::config::windows_cmd_enabled(),
        crate::ambient_brush::installed(),
        shell_engine(),
    ) else {
        unreachable!("bridled dispatch cannot bypass confinement")
    };
    // A lease also belongs to native Git recovery. Only the explicit build
    // entry point supplies a build network policy; ordinary shell/Git retain
    // their existing floor regardless of resource ownership.
    let policy = sandbox_policy.unwrap_or_else(ShellFence::ordinary);
    // A compound build needs a per-spawn interceptor. A plain system
    // shell cannot enforce separate scopes inside the compound source.
    let engine = if policy.build_profile.is_some() {
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            return Err(agent_bridle::ToolError::denied("compound builds require a confined Brush worker on this platform. Use a single build_exec call instead."));
        }
        crate::ShellEngine::Brush
    } else {
        engine
    };
    let mut bindings = crate::launch_authority::LaunchFsBindings::current();
    bindings.retain(caveats);
    let dispatch_caveats = if command_broker.is_some() {
        bindings.for_broker_spawn(dispatch_caveats)
    } else {
        bindings.for_spawn(dispatch_caveats)
    };
    let registry = bridle_registry(
        engine,
        policy,
        live.as_ref().map(LiveOutputSession::relay),
        wall,
        held_read_roots,
        execution_lease.clone(),
        command_broker,
    );
    let grant = registry.mint_grant(dispatch_caveats);
    // The selected budget is engine configuration, not an extra model field in
    // Brush/Host's private shell schema. SafeSubset uses the same configured default.
    if let Some(args) = args.as_object_mut() {
        args.remove("timeout_secs");
    }
    let result = match strength_floor {
        Some(floor) => {
            registry
                .dispatch_with_enforcement_floor("shell", args, &grant, floor)
                .await
        }
        None => registry.dispatch("shell", args, &grant).await,
    };
    if let Some(live) = live.as_mut() {
        let ordinary_completion = result
            .as_ref()
            .ok()
            .and_then(|envelope| envelope.get("timed_out"))
            .and_then(serde_json::Value::as_bool)
            != Some(true);
        if result.is_ok() && ordinary_completion {
            live.finish_after_observer();
        } else {
            live.finish();
        }
    }
    result.map(|mut envelope| {
        envelope["timeout_secs"] = wall.as_secs().into();
        envelope
    })
}

/// #2636: the EXACT message emitted only when `run_command` is refused
/// before anything ran, purely for missing declared filesystem authority —
/// the one denial shape a #2628 rerun is allowed to bind to (round1 finding
/// 3). Any other `Denied` result (a broker-bearing runtime refusal, a build
/// fence, a compound command that partially ran) must never enter that slot.
#[cfg(feature = "confine")]
pub(super) const UNGRANTED_FS_AUTHORITY_DENIAL: &str =
    "capability denied: declared filesystem authority was not granted for this command";

/// Parse the entire invocation manifest before any approval can be consumed.
pub(super) fn declared_filesystem_requests(
    args: &serde_json::Value,
    cmd: &str,
    cwd: &str,
) -> Result<Vec<PermissionRequest>, String> {
    let mut requests = Vec::new();
    for (field, kind) in [
        ("fs_read", DenialKind::FsRead),
        ("fs_write", DenialKind::FsWrite),
    ] {
        let Some(value) = args.get(field) else {
            continue;
        };
        let invalid = || {
            format!(
                "error: run_command {field} must be an array of nonempty absolute paths without NUL bytes"
            )
        };
        for value in value.as_array().ok_or_else(invalid)? {
            let target = value.as_str().ok_or_else(invalid)?;
            if target.is_empty()
                || target.contains('\0')
                || !std::path::Path::new(target).is_absolute()
            {
                return Err(invalid());
            }
            if !requests
                .iter()
                .any(|request: &PermissionRequest| request.kind == kind && request.target == target)
            {
                requests.push(PermissionRequest {
                    tool: "run_command".into(),
                    kind,
                    target: target.into(),
                    reason: format!("declared {field} for command {cmd:?} in {cwd:?}"),
                    harness_bound: false,
                });
            }
        }
    }
    Ok(requests)
}

/// The read request for a command directory outside `caveats.fs_read`, named
/// as the shell resolves it (a grant of a symlink's own name would not cover
/// the retry). Unbound grants may cover either spelling. A launch grant
/// must cover the resolved target. Returns `None` when covered or the
/// directory does not resolve: that is the shell's error to report.
#[cfg(feature = "confine")]
fn command_directory_request(
    cmd: &str,
    cwd: &str,
    caveats: &newt_policy::caveats::Caveats,
) -> Option<PermissionRequest> {
    let resolved = std::fs::canonicalize(cwd).ok()?;
    let target = resolved.to_str()?;
    let bindings = crate::launch_authority::LaunchFsBindings::current();
    let readable = bindings.permits_read_directory(&caveats.fs_read, &resolved, |unbound| {
        newt_policy::caveats::permits_path(unbound, cwd)
            || newt_policy::caveats::permits_path(unbound, target)
    });
    let target = if bindings.is_empty() {
        target
    } else {
        dunce::simplified(&resolved).to_str()?
    };
    (!readable).then(|| PermissionRequest {
        tool: "run_command".into(),
        kind: DenialKind::FsRead,
        target: target.into(),
        reason: format!("command {cmd:?} starts in this directory"),
        harness_bound: false,
    })
}

pub(super) fn permits_filesystem_request(
    caveats: &newt_policy::caveats::Caveats,
    request: &PermissionRequest,
) -> bool {
    let scope = match request.kind {
        DenialKind::FsRead => &caveats.fs_read,
        DenialKind::FsWrite => &caveats.fs_write,
        _ => return false,
    };
    newt_policy::caveats::permits_path(scope, &request.target)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn exec_confined_command(
    cmd: &str,
    // The directory the command runs in (#1159): the workspace root for
    // lifecycle, or a resolved workspace-confined cwd for run_command.
    cwd: &str,
    workspace: &str,
    color: bool,
    tool_output_lines: usize,
    caveats: &newt_policy::caveats::Caveats,
    filesystem_requests: &[PermissionRequest],
    exec_floor: Option<&newt_policy::caveats::Scope<String>>,
    // F19: `&mut Option<&mut dyn PermissionGate>`, not `Option<&mut dyn
    // PermissionGate>` — the double indirection is what lets a caller
    // reborrow (`permission_gate` in the `lifecycle action=run` escalation)
    // for a SECOND sequential confined call in the same turn. The plain
    // `Option<&mut dyn Trait>` shape can't be reborrowed twice: each callee's
    // elided signature ties the trait object's own lifetime bound to the
    // reference's, so a second call can't be typed as "shorter-lived" than
    // the first — see `confirm_unrestricted_fs_mutation`'s param for the
    // same pattern already in this file.
    permission_gate: &mut Option<&mut dyn PermissionGate>,
    tool_offload: bool,
    spill_store: Option<&dyn SpillStore>,
    live_output: Option<std::sync::Arc<dyn crate::agentic::LiveOutput>>,
    presentation: &mut dyn ToolPresentation,
    command_budget: crate::RunCommandBudget,
) -> (String, ExecOutcome) {
    exec_confined_command_with_broker(
        cmd,
        cwd,
        workspace,
        color,
        tool_output_lines,
        caveats,
        filesystem_requests,
        exec_floor,
        permission_gate,
        tool_offload,
        spill_store,
        live_output,
        presentation,
        CommandGuard::default(),
        &mut None,
        None,
        None,
        None,
        command_budget,
    )
    .await
}

/// A report may borrow current read and exec grants, never the commit
/// broker, a mutation lease or the ordinary prompt-and-retry path.
pub(super) enum CommandGuard {
    Normal {
        broker: Option<std::sync::Arc<dyn crate::sandbox_seam::CommandBroker>>,
        lease: Option<std::sync::Arc<dyn Send + Sync>>,
    },
    GitInventory,
}

impl Default for CommandGuard {
    fn default() -> Self {
        Self::Normal {
            broker: None,
            lease: None,
        }
    }
}

/// Broker-bearing native commands use Brush's runtime external-command hook.
/// Without `confine`, `exec_bridled` refuses before command execution, permission
/// prompts/grants or scratch allocation; the existing host-route checks still apply.
///
/// #2689: a structured exec denial takes the operator to the SAME interactive
/// `permission_gate.ask_with_caveats` prompt as any other exec denial. The
/// retry in `exec_bridled` replays THIS SAME call — with `command_broker` still
/// attached, so the attribution/signing policy applies to the replay exactly
/// as it would have to the original attempt — ONLY when
/// `requests_are_replay_safe` (reused from `tools.rs`, #2691 round 3) proves
/// every denied request is an EXEC denial AND the denied command is a
/// single simple command: no chain, substitution, pipeline, loop, or
/// redirect that could already have run an earlier stage's effect, or would
/// repeat one on replay. A net denial is never replay-safe — its target is
/// a host, not the command's executable. Anything else records the call-local
/// allow-once grant in the gate's pending-once queue and reports the grant
/// without replaying, so the model's own retry picks it up with no second
/// prompt. This is the model-synchronous retry inside one call; it is
/// distinct from the model-driven `request_permissions`/`PendingRerun`
/// replay in `tools.rs`, which still excludes a commit-broker command
/// (`commit_broker_used`).
#[allow(clippy::too_many_arguments)]
pub(super) async fn exec_confined_command_with_broker(
    cmd: &str,
    cwd: &str,
    workspace: &str,
    color: bool,
    tool_output_lines: usize,
    caveats: &newt_policy::caveats::Caveats,
    filesystem_requests: &[PermissionRequest],
    exec_floor: Option<&newt_policy::caveats::Scope<String>>,
    permission_gate: &mut Option<&mut dyn PermissionGate>,
    tool_offload: bool,
    spill_store: Option<&dyn SpillStore>,
    live_output: Option<std::sync::Arc<dyn crate::agentic::LiveOutput>>,
    presentation: &mut dyn ToolPresentation,
    guard: CommandGuard,
    // #2636 finding 1 / #2681: typed signal for a structured pre-exec denial
    // — set to the missing authority set whenever a STRUCTURED denial (a
    // missing declared FS request, or an exec/net denial the confined shell
    // reported) is what's returned to the model. Only these paths produce a
    // rerun-eligible slot; child stdout that happens to contain the denial
    // string does not.
    pre_exec_missing: &mut Option<Vec<PermissionRequest>>,
    retry_authorized: Option<&std::sync::OnceLock<()>>,
    timeout_secs: Option<u64>,
    adopted: Option<&crate::worktree_adoption::AdoptedWorktree>,
    command_budget: crate::RunCommandBudget,
) -> (String, ExecOutcome) {
    presentation.execution_command(cmd, cwd);
    // #2759: adoption is not liftable by an exec or filesystem approval.
    // Keep structural refusals out of both prompts and the pending-rerun slot.
    if let Some(policy) = adopted {
        if filesystem_requests.iter().any(|request| {
            request.kind == DenialKind::FsWrite
                && policy.blocked(std::path::Path::new(&request.target))
        }) {
            return (policy.notice(), ExecOutcome::Denied);
        }
    }
    // #2558 (HANDOFF item 2): refuse a same-file redirect (`cmd f > f`)
    // BEFORE either lane below runs anything — this is the single choke
    // point both the confined dispatch and the `--yolo` host-bypass share.
    if let Some(refusal) = same_file_redirect_refusal(cmd, cwd) {
        return with_denial_context((refusal, ExecOutcome::Denied), workspace, cwd, None);
    }

    // Venv injection (#783): the confined shell carries the venv via
    // agent-bridle's structured `env` seam (see `confined_dispatch_args` /
    // `venv_env_map`), NOT by prepending `export …;` to the command — an
    // `export` builtin is not a program, so the safe-subset engine refuses it on
    // a compound command (the #783 root cause). `cmd_with_venv` (the
    // `export …;`-prefixed form) is built ONLY for the host-bypass path below:
    // that runs on a real `/bin/sh` where `export` is a genuine builtin.
    let cmd_with_venv = match venv_cmd_prefix() {
        Some(prefix) => format!("{prefix}{cmd}"),
        None => cmd.to_string(),
    };

    // INTERIM (#297): --disable-ocap / --yolo / NEWT_DISABLE_OCAP=1 — run the
    // command UNCONFINED on the host shell instead of the bridle's confined
    // shell. Nothing is denied here, so the #263 permission gate below is never
    // consulted. #307 FLOOR: a named-permission-preset clamp WINS over the
    // bypass — the unconfined host path is taken ONLY if the floor permits this
    // command's leading token; else it falls through to the confined shell,
    // which enforces the already-clamped `caveats`, or refuses when the backend
    // is absent. `None` keeps the bypass bit-for-bit.
    let discover = || {
        (
            crate::config::windows_cmd_enabled(),
            crate::ambient_brush::installed(),
            shell_engine(),
        )
    };
    #[cfg(test)]
    let (windows_cmd, runner_available, engine) =
        super::command_probe::with_io(|_| (false, true, crate::ShellEngine::SafeSubset))
            .unwrap_or_else(discover);
    #[cfg(not(test))]
    let (windows_cmd, runner_available, engine) = discover();
    let route = select_shell_route(
        ocap_disabled() && !matches!(guard, CommandGuard::GitInventory),
        matches!(
            guard,
            CommandGuard::Normal {
                broker: Some(_),
                ..
            }
        ),
        matches!(guard, CommandGuard::Normal { lease: Some(_), .. }),
        exec_floor_permits(exec_floor, cmd),
        cfg!(windows),
        windows_cmd,
        runner_available,
        engine,
    );
    let host_bypass = !matches!(route, ShellRoute::Bridled(_));

    // #1176: shadow-OCAP — record the authority a leash WOULD have gated on
    // whenever this command runs UNCONFINED: the yolo/disable-ocap host bypass
    // above, OR a --full-access session (its caveats are `Caveats::top()`, so
    // the confined bridle dispatch below runs effectively unconfined and would
    // otherwise learn nothing). A genuinely confined session is not recorded —
    // its leash is real. No-op unless recording is armed (NEWT_FLIGHT_RECORDER).
    // `newt ocap propose` folds the capture into reviewable policy candidates.
    if shadow_records(
        host_bypass,
        crate::confined_exec::BACKEND_COMPILED && full_access_requested(),
    ) {
        let record = || crate::flight_recorder::log_unconfined(cmd);
        #[cfg(test)]
        if super::command_probe::with_io(|probe| {
            probe
                .exec_records
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })
        .is_none()
        {
            record();
        }
        #[cfg(not(test))]
        record();
    }

    if host_bypass {
        static FALLBACK_SHOWN: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(false);
        if let Some(notice) =
            missing_runner_notice(route, crate::config::windows_cmd_enabled(), &FALLBACK_SHOWN)
        {
            presentation.preview(notice, 1);
        }
        let mut live = LiveOutputSession::start(live_output);
        let run = host_shell_dispatch(
            route,
            if route == ShellRoute::BashSh {
                &cmd_with_venv
            } else {
                // Neither the dedicated runner nor cmd needs a POSIX export
                // prefix. Windows PATH is supplied in the child environment.
                cmd
            },
            cwd,
            live.as_ref().map(LiveOutputSession::relay),
            timeout_secs,
            command_budget,
        )
        .await;
        if let Some(live) = live.as_mut() {
            live.finish();
        }
        return match run {
            Ok(envelope) => host_result(
                &envelope,
                |envelope| {
                    let mut text = shell_envelope_output(
                        envelope,
                        tool_output_lines,
                        color,
                        tool_offload,
                        spill_store,
                        Some(&mut *presentation),
                    );
                    if let Some(hint) =
                        super::worktree::creation_failure_hint(cmd, envelope, cwd, &caveats.fs_read)
                    {
                        text.push_str(hint);
                    }
                    text
                },
                command_budget,
            ),
            Err(e) => (format!("error: {e}"), ExecOutcome::Unavailable),
        };
    }

    exec_bridled(
        cmd,
        cwd,
        workspace,
        color,
        tool_output_lines,
        caveats,
        filesystem_requests,
        permission_gate,
        tool_offload,
        spill_store,
        live_output,
        presentation,
        guard,
        pre_exec_missing,
        retry_authorized,
        timeout_secs,
        adopted,
        command_budget,
    )
    .await
}

#[cfg(not(feature = "confine"))]
#[allow(clippy::too_many_arguments)]
async fn exec_bridled(
    _cmd: &str,
    _cwd: &str,
    _workspace: &str,
    _color: bool,
    _tool_output_lines: usize,
    _caveats: &newt_policy::caveats::Caveats,
    _filesystem_requests: &[PermissionRequest],
    _permission_gate: &mut Option<&mut dyn PermissionGate>,
    _tool_offload: bool,
    _spill_store: Option<&dyn SpillStore>,
    _live_output: Option<std::sync::Arc<dyn crate::agentic::LiveOutput>>,
    _presentation: &mut dyn ToolPresentation,
    _guard: CommandGuard,
    _pre_exec_missing: &mut Option<Vec<PermissionRequest>>,
    _retry_authorized: Option<&std::sync::OnceLock<()>>,
    _timeout_secs: Option<u64>,
    _adopted: Option<&crate::worktree_adoption::AdoptedWorktree>,
    _command_budget: crate::RunCommandBudget,
) -> (String, ExecOutcome) {
    // At the shell boundary: no user command and no backend, no permission prompt
    // or grant, no scratch allocation. Earlier routed built-ins and native operations
    // retain their own boundaries.
    (
        "error: this build has no confined shell; this invocation cannot run on the host route. No command ran.".into(),
        ExecOutcome::Unavailable,
    )
}

#[cfg(feature = "confine")]
#[allow(clippy::too_many_arguments)]
async fn exec_bridled(
    cmd: &str,
    cwd: &str,
    workspace: &str,
    color: bool,
    tool_output_lines: usize,
    caveats: &newt_policy::caveats::Caveats,
    filesystem_requests: &[PermissionRequest],
    permission_gate: &mut Option<&mut dyn PermissionGate>,
    tool_offload: bool,
    spill_store: Option<&dyn SpillStore>,
    live_output: Option<std::sync::Arc<dyn crate::agentic::LiveOutput>>,
    presentation: &mut dyn ToolPresentation,
    guard: CommandGuard,
    pre_exec_missing: &mut Option<Vec<PermissionRequest>>,
    retry_authorized: Option<&std::sync::OnceLock<()>>,
    timeout_secs: Option<u64>,
    adopted: Option<&crate::worktree_adoption::AdoptedWorktree>,
    command_budget: crate::RunCommandBudget,
) -> (String, ExecOutcome) {
    // A proactive session grant can change standing authority during this
    // turn. Refresh before spawning: a child filesystem refusal is not a
    // structured denial that can enter the permission-retry path below.
    let refreshed = match permission_gate.as_deref_mut() {
        Some(gate) => match gate.refresh_caveats(caveats) {
            PermissionDecision::Allow(current) => Some(current),
            PermissionDecision::Deny => {
                return with_denial_context(
                    (
                        "capability denied: current permission authority was refused".to_string(),
                        ExecOutcome::Denied,
                    ),
                    workspace,
                    cwd,
                    None,
                );
            }
        },
        None => None,
    };
    let caveats = refreshed.as_ref().unwrap_or(caveats);

    // Apply this ceiling after refreshing session permissions. No cached
    // grants, prompts or retries can widen the reviewed run. Require the
    // kernel to enforce the file and network restrictions on descendants.
    let mut no_prompts = None;
    let restricted;
    let (caveats, permission_gate, command_broker, execution_lease, floor) = match guard {
        CommandGuard::Normal { broker, lease } => (caveats, permission_gate, broker, lease, None),
        CommandGuard::GitInventory => {
            restricted = newt_policy::caveats::Caveats {
                fs_write: crate::Scope::none(),
                net: crate::Scope::none(),
                ..dispatch_caveats_for_command(caveats)
            };
            (
                &restricted,
                &mut no_prompts,
                None,
                None,
                Some(agent_bridle::EnforcementFloor::CONFINED),
            )
        }
    };

    // Bind an operator-approved invocation before inspection: interpreters are
    // deliberately opaque to inspect_shell, but an exact command/cwd retry can
    // still use its exact granted executable paths. Proactive target-only grants
    // retain their existing statically inspected matching behavior below.
    let review = permission_gate
        .as_ref()
        .and_then(|_| super::script_review::capture(cmd, cwd, caveats));
    let retry_key = super::script_review::retry_key(cmd, review.as_ref().map(|(_, review)| review));
    let bound = permission_gate.as_deref_mut().map(|gate| {
        let mut current = gate.apply_command_retry(&retry_key, cwd, caveats);
        for program in crate::shell_inspect::known_delegated_programs(cmd) {
            current = gate.apply_pending_once(DenialKind::Exec, &program, &current);
            if let Some(target) = host_path_lookup(&program) {
                current = gate.apply_pending_once(DenialKind::Exec, &target, &current);
            }
        }
        let Ok(inspection) = crate::shell_inspect::inspect_shell(cmd) else {
            return current;
        };
        let commands = inspection.commands;
        for program in commands.iter().filter_map(|c| c.program.as_deref()) {
            current = gate.apply_pending_once(DenialKind::Exec, program, &current);
        }
        current
    });
    let caveats = bound.as_ref().unwrap_or(caveats);

    // #3693: the directory a command starts in is read authority it needs
    // before anything runs. Past this point the shell refuses it with an error
    // that names no grantable target, so the operator was never asked. Only an
    // interactive session asks; without a gate the shell's refusal stands.
    let needed: Vec<_> = filesystem_requests
        .iter()
        .cloned()
        .chain(
            permission_gate
                .as_ref()
                .and_then(|_| command_directory_request(cmd, cwd, caveats)),
        )
        .collect();
    let missing: Vec<_> = needed
        .iter()
        .filter(|request| !permits_filesystem_request(caveats, request))
        .cloned()
        .collect();
    let evidence = newt_policy::permissions::ShellReview {
        command: cmd,
        cwd,
        activity: live_output.as_ref().and_then(|sink| sink.activity_id()),
        script: None,
    };
    let admitted = if missing.is_empty() {
        None
    } else {
        let decision = permission_gate
            .as_deref_mut()
            .map(|gate| gate.ask_with_command_review(caveats, &missing, Some(evidence)));
        match decision {
            Some(PermissionDecision::Allow(allowed))
                if needed
                    .iter()
                    .all(|request| permits_filesystem_request(&allowed, request)) =>
            {
                Some(allowed)
            }
            _ => {
                *pre_exec_missing = Some(missing);
                return with_denial_context(
                    (UNGRANTED_FS_AUTHORITY_DENIAL.into(), ExecOutcome::Denied),
                    workspace,
                    cwd,
                    Some(caveats),
                );
            }
        }
    };
    let caveats = admitted.as_ref().unwrap_or(caveats);

    // #783: RAW cmd + venv via the env seam — never the `export …;` prefix,
    // which the confined safe-subset engine refuses.
    let mut dispatch_args = confined_dispatch_args(cmd, cwd, caveats);
    if floor.is_some() {
        dispatch_args["env"]["GIT_OPTIONAL_LOCKS"] = serde_json::json!("0");
    }
    dispatch_args["timeout_secs"] = serde_json::json!(timeout_secs);
    let preflight = descendant_exec_denial(cmd, caveats, host_path_lookup);
    let no_command_ran = preflight.is_some();
    let dispatched = match preflight {
        Some(denied) => Ok(denied),
        None => {
            dispatch_bridled_shell_with_floor(
                dispatch_args.clone(),
                caveats,
                live_output.clone(),
                floor,
                execution_lease.clone(),
                command_broker.clone(),
                Vec::new(),
                command_wall(cmd, timeout_secs, command_budget),
                None,
            )
            .await
        }
    };
    let result = match dispatched {
        // The confined shell ran. Its envelope carries
        // `{ exit_code, stdout, stderr, timed_out, ... }` plus — when the leash
        // refused a capability — the STRUCTURED denial fields
        // `{ denied: true, denials: [{ kind, target, reason }] }`. In free-form
        // mode an out-of-scope command is denied *inside* the shell by the brush
        // interceptor (the command genuinely does not run); we lift that to the
        // capability-denied UX by reading the structured `denied` field — NEVER
        // a stderr grep.
        Ok(envelope) => {
            if envelope_denied(&envelope) {
                // Repair evidence is distinct from the prompted-decision log: keep
                // the redacted raw command + structured refusal even when prompting
                // is off or the operator allows it. This is what lets `newt ocap
                // denials` distinguish a policy gap from a parser/implementation
                // defect instead of repeatedly granting a bogus target.
                crate::denial_journal::record_envelope(
                    cmd,
                    cwd,
                    crate::denial_journal::DenialStage::Initial,
                    &envelope,
                );
                if let Some(notice) = worktree_denial_notice(adopted, &envelope, cwd) {
                    return (notice, ExecOutcome::Denied);
                }
                // #2689: a broker-bearing command (a native Git commit — see
                // `needs_commit_broker`) takes the SAME operator-prompt path
                // as any other exec denial below. It used to return here
                // unconditionally, before `permission_gate.ask_with_caveats`
                // was ever called — so an operator's "allow once" had nothing
                // to land on and a broker-bearing commit could never be let
                // through without a durable grant. The retry a few lines down
                // carries `command_broker` along, so the broker's
                // attribution/signing policy still applies to the replay.
                //
                // #263: an interactive gate may turn this denial into a human grant.
                // ONE consult + ONE re-execution per call: a second denial (a
                // different target reached on the re-run) surfaces as the standard
                // envelope — the model can retry, which prompts afresh.
                //
                // F19/#2541 round 2: REBORROW (`as_deref_mut`), never `take()`. Taking
                // permanently empties the caller's `&mut Option<&mut dyn PermissionGate>`
                // — the exact double indirection `lifecycle_run_with_escalation` relies on
                // to reuse the SAME gate for its second confined call. `take()` here left
                // that second call (`run_confined_build_lane`) with `permission_gate ==
                // None` whenever THIS run's denial had just been allowed and the re-dispatch
                // then timed out: the escalation refused "requires explicit … authority"
                // without ever asking the operator who just said yes. Nothing below this
                // block touches `permission_gate` again, so reborrowing costs nothing here.
                if let Some(gate) = permission_gate.as_deref_mut() {
                    // #905: promptable exec denials OR net-host denials (agent-bridle
                    // #196). On Allow, the re-mint widens the matching axis (net adds
                    // the host to the allow-list), so the proxy admits it on re-run.
                    if let Some(requests) =
                        exec_denial_requests(&envelope).or_else(|| net_denial_requests(&envelope))
                    {
                        // Replay depends on what failed before any approval.
                        // The host may need to ask for a different executable
                        // to run that same command through the broker.
                        let replay_safe =
                            no_command_ran || requests_are_replay_safe(&requests, cmd);
                        #[cfg(target_os = "macos")]
                        let requests = if command_broker.is_some() {
                            git_approval_requests(requests)
                        } else {
                            requests
                        };
                        let script = review
                            .as_ref()
                            .filter(|(interpreter, _)| {
                                requests.iter().all(|req| {
                                    req.kind == DenialKind::Exec
                                        && std::path::Path::new(&req.target)
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            == Some(interpreter.as_str())
                                })
                            })
                            .map(|(_, review)| review);
                        if let PermissionDecision::Allow(widened) = gate.ask_with_command_review(
                            caveats,
                            &requests,
                            Some(newt_policy::permissions::ShellReview { script, ..evidence }),
                        ) {
                            if script.is_some()
                                && super::script_review::capture(cmd, cwd, caveats) != review
                            {
                                return (
                                    "capability denied: script changed during review. Request approval again.".into(),
                                    ExecOutcome::Denied,
                                );
                            }
                            // #2691: Allow is not evidence that every requested axis/target
                            // was granted. Never mint a pending grant from an insufficient reply.
                            use newt_policy::caveats::CaveatsExt as _;
                            if !requests.iter().all(|request| match request.kind {
                                DenialKind::Exec => widened.permits_exec(&request.target),
                                DenialKind::Net => widened.permits_net(&request.target),
                                _ => false,
                            }) {
                                return with_denial_context(
                                    ("capability denied: returned authority does not cover the requested targets".into(), ExecOutcome::Denied),
                                    workspace,
                                    cwd,
                                    Some(caveats),
                                );
                            }
                            // #2689/#2691 round 3: this denial fired
                            // mid-dispatch, so an earlier stage of `cmd` may
                            // already have run a real effect, or may be the
                            // ONE effect a whole-command replay would repeat
                            // (see `requests_are_replay_safe`'s doc comment in
                            // `tools.rs` for both measured shapes — reused
                            // here rather than a second predicate). Replay
                            // only when EVERY denied request is an EXEC
                            // denial AND provably a single simple command
                            // naming it; a net denial's target is a host, not
                            // the command's executable, and never auto-
                            // replays even when it coincidentally shares a
                            // name with the program. Otherwise hold the grant
                            // in the gate's pending-once queue for the
                            // model's own next matching call instead of
                            // spending it on a replay that could duplicate an
                            // effect.
                            // A preflight refusal ran no stage, even in a pipeline.
                            // Execute once with the widened invocation so an unused
                            // parent allow-once grant is not lost on a later retry.
                            if !replay_safe {
                                if requests
                                    .iter()
                                    .all(|request| request.kind == DenialKind::Exec)
                                {
                                    gate.queue_command_retry(&retry_key, cwd, &requests);
                                    if let Some(ready) = retry_authorized {
                                        let _ = ready.set(());
                                    }
                                } else {
                                    for request in &requests {
                                        gate.queue_pending_once(request.kind, &request.target);
                                    }
                                }
                                let mut granted = requests
                                    .iter()
                                    .map(|request| {
                                        permission_granted_result(
                                            request.kind.as_str(),
                                            &request.target,
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                if script.is_some_and(|review| review.source.is_ok()) {
                                    granted.push_str(
                                        " This retry is bound to the reviewed script contents.",
                                    );
                                }
                                return with_denial_context(
                                    (granted, ExecOutcome::Denied),
                                    workspace,
                                    cwd,
                                    Some(&widened),
                                );
                            }
                            if !filesystem_requests
                                .iter()
                                .all(|request| permits_filesystem_request(&widened, request))
                            {
                                return with_denial_context(
                                    ("capability denied: declared filesystem authority was not retained for this command".into(), ExecOutcome::Denied),
                                    workspace,
                                    cwd,
                                    None,
                                );
                            }
                            // Preserve both the broker policy and recovery lease on
                            // retry: approval does not remove either ownership boundary.
                            let retried = match dispatch_bridled_shell_with_floor(
                                dispatch_args,
                                &widened,
                                live_output,
                                None,
                                execution_lease.clone(),
                                command_broker,
                                Vec::new(),
                                command_wall(cmd, timeout_secs, command_budget),
                                None,
                            )
                            .await
                            {
                                Ok(env2) if envelope_denied(&env2) => {
                                    crate::denial_journal::record_envelope(
                                        cmd,
                                        cwd,
                                        crate::denial_journal::DenialStage::AfterGrant,
                                        &env2,
                                    );
                                    (
                                        worktree_denial_notice(adopted, &env2, cwd).unwrap_or_else(
                                            || denied_run_command_result(&env2, color),
                                        ),
                                        ExecOutcome::Denied,
                                    )
                                }
                                Ok(env2) => confined_result(
                                    cmd,
                                    cwd,
                                    &env2,
                                    &widened,
                                    color,
                                    |envelope| {
                                        shell_envelope_output(
                                            envelope,
                                            tool_output_lines,
                                            color,
                                            tool_offload,
                                            spill_store,
                                            Some(&mut *presentation),
                                        )
                                    },
                                    command_budget,
                                ),
                                Err(e) => dispatch_error_result(e),
                            };
                            return with_denial_context(retried, workspace, cwd, Some(&widened));
                        }
                    }
                }
                // #2681: no gate, a non-exec-shaped denial, or the gate
                // declined — the plain denial below is what the model
                // receives, so an exec denial is replay-eligible exactly
                // like the FS pre-flight check already is above. A `None`
                // here (not exec-only, or no denials) leaves the slot
                // untouched, matching the FS path's "only a real miss
                // populates it" shape.
                if let Some(requests) = exec_denial_requests(&envelope) {
                    *pre_exec_missing = Some(requests);
                }
            }
            confined_result(
                cmd,
                cwd,
                &envelope,
                caveats,
                color,
                |envelope| {
                    shell_envelope_output(
                        envelope,
                        tool_output_lines,
                        color,
                        tool_offload,
                        spill_store,
                        Some(&mut *presentation),
                    )
                },
                command_budget,
            )
        }
        // An argv-mode leash denial, or an error from inside the tool — surface
        // the reason; the dispatch error Display is safe to show.
        Err(e) => dispatch_error_result(e),
    };
    with_denial_context(result, workspace, cwd, Some(caveats))
}

/// Preserve the dispatch error alongside the execution class returned to the
/// tool-event funnel. Both initial dispatch and the existing grant retry use it.
#[cfg(feature = "confine")]
pub(super) fn dispatch_error_result(error: agent_bridle::ToolError) -> (String, ExecOutcome) {
    // Bridle reports a failed current_exe/canonicalize as Denied before
    // starting the worker. Match only its dispatch error, never shell output.
    if let agent_bridle::ToolError::Denied { reason } = &error {
        if let Some(cause) = reason.strip_prefix("worker executable is invalid: ") {
            return (
                format!(
                    "error: Shell worker unavailable. The {title} executable may have been updated. \
                    No command ran. Do not retry or request access. Use file tools and \
                    ask the operator to restart {title}. {cause}", title = crate::build_info::agent_title()
                ),
                ExecOutcome::Unavailable,
            );
        }
    }
    let outcome = if matches!(error, agent_bridle::ToolError::Denied { .. }) {
        ExecOutcome::Denied
    } else {
        ExecOutcome::Unavailable
    };
    (format!("error: {error}"), outcome)
}

fn with_denial_context(
    (mut text, outcome): (String, ExecOutcome),
    workspace: &str,
    cwd: &str,
    caveats: Option<&newt_policy::caveats::Caveats>,
) -> (String, ExecOutcome) {
    if outcome == ExecOutcome::Denied {
        text.push('\n');
        text.push_str(&denial_context(workspace, Some(cwd), caveats));
    }
    (text, outcome)
}

/// #2315: the class of a completed envelope from its own facts — structured
/// denial, then the `timed_out` flag (NOT exit 124, which a check wrapped in
/// GNU `timeout` returns on its own), then the exit status.
pub(super) fn envelope_outcome(envelope: &serde_json::Value) -> ExecOutcome {
    if envelope_denied(envelope) {
        ExecOutcome::Denied
    } else if envelope
        .get("timed_out")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        ExecOutcome::TimedOut
    } else if envelope
        .get("exit_code")
        .and_then(serde_json::Value::as_i64)
        == Some(0)
    {
        ExecOutcome::Passed
    } else {
        ExecOutcome::Failed
    }
}

/// The confined lane's result for an envelope no grant widened: each rendering
/// is paired with the class of the branch that chose it, so the class and the
/// text the model reads cannot disagree.
#[cfg(any(test, feature = "confine"))]
pub(super) fn confined_result(
    cmd: &str,
    cwd: &str,
    envelope: &serde_json::Value,
    caveats: &newt_policy::caveats::Caveats,
    color: bool,
    render: impl FnOnce(&serde_json::Value) -> String,
    command_budget: crate::RunCommandBudget,
) -> (String, ExecOutcome) {
    if envelope_denied(envelope) {
        return (
            denied_run_command_result(envelope, color),
            ExecOutcome::Denied,
        );
    }
    // #2274: a 127 with no structured denial is an ABSENCE, not an
    // ordinary failure. Name it before it renders as the ambiguous
    // `error: command exited 127`, which is indistinguishable from a
    // broken machine. Returns None for everything else, so ordinary
    // output and ordinary failures fall through untouched.
    if let Some(refusal) = absent_binary_refusal(envelope, &caveats.exec) {
        return (refusal, ExecOutcome::Unavailable);
    }
    // A later pipeline or `;` stage sets the exit code, so a missing `rg` in
    // `rg … | head` exits 0 and a live run showed only brush's bare
    // `command not found: rg`. Keep the output, and name the absence too.
    let absent = absent_program_note(envelope, &caveats.exec);
    // #2273 → #2629 round 2: a 126 with no structured denial gets a note that
    // a refusal MAY have happened and that the target and axis are unknown.
    // It is not classified as a denial and names no grant; see
    // [`unstructured_exit_126_note`] for why the renderer it replaces could
    // not be trusted to.
    let unstructured_126 = unstructured_exit_126_note(envelope);
    // #2629 (revised): a child exec the sandbox refused (e.g. git's own
    // `fatal: cannot exec 'branch': Permission denied`) is neither 126 nor 127
    // at the TOP level — the parent ran fine, only its internal spawn of a
    // helper failed, so it reaches the model as UNSTRUCTURED stderr with no
    // axis or target. That refusal is invisible to the interceptor's `denials`
    // array (only the top-level spawn is instrumented, see #2421), and the
    // parent's own exit code is neither 126 nor 127, so there is NO trusted
    // sandbox refusal evidence to key a structured denial off. Per the review
    // on #2633, child-controlled stderr is not authoritative and must not be
    // promoted to a `capability denied` assertion or used to pick an exec-
    // grant target, so the raw stderr passes through unannotated and the
    // honest outcome (Failed) is kept. A structured, invocation-bound refusal
    // from the leash/interceptor seam (#2421) is what would be needed before
    // this can be rendered as a named denial.
    let outcome = envelope_outcome(envelope);
    let mut text = render(envelope);
    if let Some(hint) = super::worktree::creation_failure_hint(cmd, envelope, cwd, &caveats.fs_read)
    {
        text.push_str(hint);
    }
    if let Some(note) = absent {
        text.push('\n');
        text.push_str(&note);
    }
    if let Some(note) = unstructured_126 {
        text.push_str(note);
    }
    if outcome == ExecOutcome::TimedOut {
        text.push_str(&timed_out_note(
            envelope
                .get("timeout_secs")
                .and_then(serde_json::Value::as_u64)
                .map(std::time::Duration::from_secs)
                .unwrap_or_else(|| dispatch_wall(cmd, command_budget)),
            command_budget,
        ));
    }
    (text, outcome)
}

/// How long `lifecycle action=build` may run: the sanctioned lane for work that
/// outlives the `run_command` wall.
pub(super) const LIFECYCLE_BUILD_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(30 * 60);

/// The literal call the coaching shows, so a model copies a valid shape instead
/// of inventing `phase="build"`.
const LIFECYCLE_BUILD_CALL: &str = r#"{"action":"build","phase":"test"}"#;

pub(super) const RUN_COMMAND_MAX_SECS: u64 = crate::RunCommandBudget::MAX_SECS;

#[cfg(test)]
pub(super) fn command_budget_seconds(configured: Option<&str>, requested: Option<u64>) -> u64 {
    crate::RunCommandBudget::from_configured(configured).seconds(requested)
}

/// The selected wall must also be the safe-subset engine's default, not only its ceiling.
#[cfg(feature = "confine")]
pub(super) fn shell_limits(wall: std::time::Duration) -> agent_bridle::LimitsPolicy {
    let default = agent_bridle::LimitsPolicy::default();
    agent_bridle::LimitsPolicy {
        default_timeout_secs: wall.as_secs(),
        max_timeout_secs: wall.as_secs().max(default.max_timeout_secs),
        ..default
    }
}

pub(super) fn command_wall(
    cmd: &str,
    requested: Option<u64>,
    command_budget: crate::RunCommandBudget,
) -> std::time::Duration {
    if super::build_shell::has_build_work(cmd) {
        build_wall(requested, command_budget)
    } else {
        std::time::Duration::from_secs(command_budget.seconds(requested))
    }
}

/// Prepared build work, including repository hooks, uses the build budget.
/// Explicit per-call hang guards retain the ordinary bounded override.
pub(super) fn build_wall(
    requested: Option<u64>,
    command_budget: crate::RunCommandBudget,
) -> std::time::Duration {
    requested
        .filter(|secs| *secs > 0)
        .map(|secs| std::time::Duration::from_secs(command_budget.seconds(Some(secs))))
        .unwrap_or(LIFECYCLE_BUILD_TIMEOUT)
}

pub(super) fn dispatch_wall(
    cmd: &str,
    command_budget: crate::RunCommandBudget,
) -> std::time::Duration {
    command_wall(cmd, None, command_budget)
}

/// What the `run_command` description tells the model about its wall, up front.
/// The lane for long builds (`lifecycle` action=build) is coached by
/// [`timed_out_note`] on the result that needs it, not here (#2949).
pub(super) fn run_command_limit_sentence(command_budget: crate::RunCommandBudget) -> String {
    format!(
        "Ordinary calls are killed after {} seconds; timeout_secs raises the limit up to {} seconds.",
        command_budget.seconds(None),
        RUN_COMMAND_MAX_SECS
    )
}

/// Appended to a timed-out confined result: the limit, that the command was
/// killed, and the lane for long builds. `wall` is the clock that actually
/// applied to this call (F20: a build-tool command gets the build wall, not
/// the default) — named explicitly, so a reader can tell why a call ran for
/// minutes instead of assuming the default 60s.
///
/// `pub(super)` (#2541 follow-up): `tools.rs`'s `escalation_result` strips
/// this exact suffix from a timed-out first run's text when the escalation
/// it recommends was just DECLINED — a result must carry ONE recommendation,
/// never this note's "use lifecycle action=build" immediately followed by
/// "build authority was declined".
pub(super) fn timed_out_note(
    wall: std::time::Duration,
    command_budget: crate::RunCommandBudget,
) -> String {
    let default = std::time::Duration::from_secs(command_budget.seconds(None));
    let wall_note = if wall == default {
        format!("{}s wall", wall.as_secs())
    } else if wall == LIFECYCLE_BUILD_TIMEOUT {
        format!(
            "{}s build-lane wall (not the default {}s)",
            wall.as_secs(),
            default.as_secs()
        )
    } else {
        format!(
            "{}s wall (per-call budget; default {}s)",
            wall.as_secs(),
            default.as_secs()
        )
    };
    // A build command already had the build lane's 30 minutes: the only
    // useful advice left is to narrow it.
    if wall == LIFECYCLE_BUILD_TIMEOUT {
        return format!(
            "\n(the command hit the {wall_note} and was killed; the output above is partial. \
             Narrow the command: one crate, one test filter.)"
        );
    }
    format!(
        "\n(the command hit the {wall_note} and was killed; the output above is partial. For a \
         build or full test run use `lifecycle` action=build, i.e. call the tool with \
         {LIFECYCLE_BUILD_CALL} ({}-minute limit, confined, offline; `phase` is the phase to run, not `build`), or \
         narrow the command.)",
        LIFECYCLE_BUILD_TIMEOUT.as_secs() / 60
    )
}

/// The host lane's result (`--unsafe-host-exec`). Same rule as the confined
/// lane: a 127 is `unavailable` only when the shell names the program it could
/// not find AND that program does not resolve on this host. Any other 127 (a
/// bare `exit 127`, a check script's own status) failed and stays repairable.
pub(super) fn host_result(
    envelope: &serde_json::Value,
    render: impl FnOnce(&serde_json::Value) -> String,
    command_budget: crate::RunCommandBudget,
) -> (String, ExecOutcome) {
    let outcome = match envelope_outcome(envelope) {
        ExecOutcome::Failed
            if envelope
                .get("exit_code")
                .and_then(serde_json::Value::as_i64)
                == Some(127)
                && host_named_missing(envelope)
                    .is_some_and(|prog| host_path_lookup(prog).is_none()) =>
        {
            ExecOutcome::Unavailable
        }
        outcome => outcome,
    };
    let mut text = render(envelope);
    // The same note, from the same owner, the confined route appends (#2882).
    if outcome == ExecOutcome::TimedOut {
        if let Some(secs) = envelope
            .get("timeout_secs")
            .and_then(serde_json::Value::as_u64)
        {
            text.push_str(&timed_out_note(
                std::time::Duration::from_secs(secs),
                command_budget,
            ));
        }
    }
    (text, outcome)
}

/// How the host shells [`host_shell_output`] runs (bash, else sh) name a
/// program they could not find: `bash: line 1: X: command not found`,
/// `sh: 1: X: not found`. A line must carry the shell's own prefix, so a
/// program printing a look-alike is not read as the shell.
const HOST_NOT_FOUND: [(&str, &str); 2] =
    [("bash: ", ": command not found"), ("sh: ", ": not found")];

/// The program the host shell last reported as not found. Stderr only NAMES
/// it; [`host_result`] decides on the exit code and resolution.
fn host_named_missing(envelope: &serde_json::Value) -> Option<&str> {
    let stderr = envelope.get("stderr")?.as_str()?;
    stderr.lines().rev().find_map(|line| {
        HOST_NOT_FOUND.iter().find_map(|(prefix, suffix)| {
            line.strip_prefix(prefix)?
                .strip_suffix(suffix)?
                .rsplit(": ")
                .next()
        })
    })
}

pub(super) async fn host_shell_dispatch(
    route: ShellRoute,
    cmd: &str,
    cwd: &str,
    live: Option<std::sync::Arc<LiveOutputRelay>>,
    timeout_secs: Option<u64>,
    command_budget: crate::RunCommandBudget,
) -> std::io::Result<serde_json::Value> {
    #[cfg(test)]
    if let Some(envelope) =
        super::command_probe::with_io(|probe| super::command_probe::Probe::ran(&probe.host))
    {
        return Ok(envelope);
    }
    let wall = command_wall(cmd, timeout_secs, command_budget);
    let run = if timeout_secs.is_none() && wall != LIFECYCLE_BUILD_TIMEOUT {
        host_shell_output(route, cmd, cwd, live, command_budget).await?
    } else {
        host_shell_output_with_timeout(route, cmd, cwd, live, wall).await?
    };
    Ok(serde_json::json!({
        "exit_code": run.exit_code,
        "timeout_secs": wall.as_secs(),
        "stdout": decode_shell_stream(&run.stdout),
        "stderr": decode_shell_stream(&run.stderr),
        // Same `timed_out` flag the confined bridle envelope carries, so the
        // host-bypass path can never wedge the session on a hung child (#297).
        "timed_out": run.timed_out,
        // Honest provenance, same field the bridle envelope always carries:
        // nothing sandboxed this run.
        "sandbox_kind": "none",
    }))
}

/// Result of a host-bypass shell run. Unlike a raw [`std::process::Output`] this
/// carries an explicit `timed_out` flag so the dispatch layer can emit the same
/// envelope shape the confined path does when a child is killed for running long.
pub(super) struct HostShellRun {
    pub(super) exit_code: i64,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
    pub(super) timed_out: bool,
}

/// The unsafe host bypass uses the same configurable, capped command budget.
fn host_exec_timeout(command_budget: crate::RunCommandBudget) -> std::time::Duration {
    std::time::Duration::from_secs(command_budget.seconds(None))
}

pub(super) fn decode_shell_stream(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => repair_bsd_cat_v_utf8(bytes)
            .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned()),
    }
}

/// macOS/BSD `cat -v` is not Unicode-aware: for a UTF-8 glyph such as `─`
/// (`e2 94 80`) it emits the lead byte raw (`e2`) and renders only the
/// continuation bytes as ASCII meta-control notation (`M-^TM-^@`). That byte
/// stream is invalid UTF-8, so a plain lossy decode becomes `�M-^TM-^@`.
///
/// Repair only that precise shape. This keeps ordinary valid UTF-8 untouched and
/// leaves unrelated binary output on the existing lossy fallback.
fn repair_bsd_cat_v_utf8(bytes: &[u8]) -> Option<String> {
    let mut repaired = Vec::with_capacity(bytes.len());
    let mut changed = false;
    let mut i = 0;
    while i < bytes.len() {
        let lead = bytes[i];
        let Some(cont_count) = utf8_continuation_count(lead) else {
            repaired.push(lead);
            i += 1;
            continue;
        };

        let mut seq = Vec::with_capacity(cont_count + 1);
        seq.push(lead);
        let mut j = i + 1;
        let mut ok = true;
        for _ in 0..cont_count {
            match parse_cat_v_meta_byte(bytes, j) {
                Some((cont, next)) if (0x80..=0xbf).contains(&cont) => {
                    seq.push(cont);
                    j = next;
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }

        if ok && std::str::from_utf8(&seq).is_ok() {
            repaired.extend_from_slice(&seq);
            changed = true;
            i = j;
        } else {
            repaired.push(lead);
            i += 1;
        }
    }

    changed.then(|| String::from_utf8(repaired).ok()).flatten()
}

fn utf8_continuation_count(lead: u8) -> Option<usize> {
    match lead {
        0xc2..=0xdf => Some(1),
        0xe0..=0xef => Some(2),
        0xf0..=0xf4 => Some(3),
        _ => None,
    }
}

fn parse_cat_v_meta_byte(bytes: &[u8], start: usize) -> Option<(u8, usize)> {
    if start + 2 > bytes.len() || &bytes[start..start + 2] != b"M-" {
        return None;
    }
    let pos = start + 2;
    match bytes.get(pos).copied()? {
        b'^' => {
            let c = bytes.get(pos + 1).copied()?;
            let low = if c == b'?' {
                0x7f
            } else if (b'@'..=b'_').contains(&c) {
                c - b'@'
            } else {
                return None;
            };
            Some((low | 0x80, pos + 2))
        }
        c if (0x20..=0x7e).contains(&c) => Some((c | 0x80, pos + 1)),
        _ => None,
    }
}

/// Drain `reader` into `output` as it arrives, so a caller that abandons the
/// drain (a timeout) still holds every byte read before it (#2882). `noise`
/// filters what is shown, never what is kept in `output` (#3997).
async fn drain_host_pipe<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    output: &mut Vec<u8>,
    live: Option<std::sync::Arc<LiveOutputRelay>>,
    stream: crate::agentic::LiveOutputStream,
    mut noise: Option<crate::ambient_shell::InteractiveNoiseFilter>,
) -> std::io::Result<()> {
    use tokio::io::AsyncReadExt as _;

    let mut chunk = [0u8; 8 * 1024];
    loop {
        let read = reader.read(&mut chunk).await?;
        if let Some(live) = live.as_ref() {
            match noise.as_mut() {
                // The pipe closed: show what the filter still holds.
                Some(noise) if read == 0 => live.write(stream, &noise.finish()),
                Some(noise) => live.write(stream, &noise.push(&chunk[..read])),
                None => live.write(stream, &chunk[..read]),
            }
        }
        if read == 0 {
            return Ok(());
        }
        output.extend_from_slice(&chunk[..read]);
    }
}

/// INTERIM (#297) host shell selection: `bash -c` with an `sh -c` fallback
/// when bash is absent — the same sh-compatible free-form mode the confined
/// shell ran, so [`venv_cmd_prefix`]'s `export …;` prefix works unchanged.
///
/// Hardened (#297) so a hung child can never wedge the turn:
/// - `kill_on_drop(true)` + `setsid` (own session and process group); on every
///   exit but a normal finish [`supervise_host_child`] `killpg`s the whole
///   group, because `kill_on_drop` alone kills only the immediate `bash`
///   (#2882).
/// - stdin redirected from `/dev/null` so a child that reads stdin sees EOF
///   instead of blocking forever waiting on a tty the agent can't feed.
/// - a [`host_exec_timeout`] wall-clock ceiling: on expiry the child is killed
///   and we return `timed_out: true` with exit code 124, matching the confined
///   path's envelope shape.
#[cfg(not(windows))]
pub(super) async fn host_shell_output(
    route: ShellRoute,
    cmd: &str,
    cwd: &str,
    live: Option<std::sync::Arc<LiveOutputRelay>>,
    command_budget: crate::RunCommandBudget,
) -> std::io::Result<HostShellRun> {
    host_shell_output_with_timeout(route, cmd, cwd, live, host_exec_timeout(command_budget)).await
}

/// newt's control-plane env vars that must NEVER flow into a host-shell child
/// (#8 / invariant 9). Three classes, all newt-internal:
///
/// - **authority switches** — an inherited `NEWT_DISABLE_OCAP` /
///   `NEWT_FULL_ACCESS` / `NEWT_UNSAFE_HOST_EXEC` / … would silently re-assert
///   authority the session did not grant: a `newt` spawned by a Yolo child would
///   re-derive Yolo from the env twin instead of a fresh operator decision (the
///   authority-switch-survives-one-hop hole);
/// - **newt's own secrets** — `NEWT_AGENT_KEY` (the capability envelope),
///   `NEWT_OPERATOR_KEY`, and `NEWT_TOKEN_PASSPHRASE` (the encrypted-token-store
///   unlock) would let the child forge capabilities or decrypt the token store;
/// - **config redirects** (#2876) — `--config-dir` / `--config` publish
///   `NEWT_CONFIG_DIR` / `NEWT_CONFIG` in newt's own env; inherited, they make
///   the user's code under test read newt's configuration. The capture paths a
///   nested newt records through (`NEWT_FLIGHT_RECORDER`, `NEWT_DENIAL_JOURNAL`)
///   are deliberately NOT listed, so they still reach the child.
///
/// Knowledge in data (three Cs): a new `NEWT_` control switch is added here. The
/// child KEEPS the operator's *general* environment — the `--full-access` /
/// `--disable-ocap` lane is the operator's explicit "run with my ambient
/// authority" opt-out, so provider credentials etc. are their deliberate grant;
/// only newt's OWN control plane is excised.
pub const CHILD_STRIPPED_AUTHORITY_ENV: &[&str] = &[
    "NEWT_DISABLE_OCAP",
    "NEWT_FULL_ACCESS",
    "NEWT_UNSAFE_HOST_EXEC",
    "NEWT_AMBIENT",
    "NEWT_BENCH_OCAP",
    "NEWT_SHELL_ENGINE",
    "NEWT_WINDOWS_CMD",
    "NEWT_SHELL_ENV_PASSTHROUGH",
    "NEWT_WRITE_PATHS",
    "NEWT_ALLOW_BUILD",
    "NEWT_READ_PATHS",
    "NEWT_NET_HOSTS",
    "NEWT_EXEC_PATHS",
    "NEWT_VENV",
    "NEWT_NO_ROUTE",
    "NEWT_AGENT_KEY",
    "NEWT_OPERATOR_KEY",
    "NEWT_TOKEN_PASSPHRASE",
    crate::config::NEWT_CONFIG_DIR_ENV,
    "NEWT_CONFIG",
];

/// Excise newt's whole control plane ([`CHILD_STRIPPED_AUTHORITY_ENV`]) from a
/// host-shell child. `env_remove` marks each key removed in the child's env plan
/// whether or not it is currently set, so no authority switch or newt secret can
/// reach the child regardless of the ambient environment.
fn strip_child_authority_env(c: &mut tokio::process::Command) {
    for key in CHILD_STRIPPED_AUTHORITY_ENV {
        c.env_remove(key);
    }
}

/// The program and argv of the `--ambient` shell for `cmd`: the operator's login shell
/// (`-l -i -c` / `-l -c`), or `/bin/sh -c` when `$SHELL` cannot be used or the login shell
/// was not found (`fallback`). The command text gets the portable `which` helper.
fn bash_sh_argv(
    shell: &crate::ambient_shell::AmbientShell,
    fallback: bool,
    cmd: &str,
) -> (std::ffi::OsString, Vec<std::ffi::OsString>) {
    use crate::ambient_shell::AmbientShell;
    let command = crate::ambient_shell::with_posix_command_discovery(cmd);
    match shell {
        AmbientShell::Login { program, args } if !fallback => {
            let mut argv: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
            argv.push(command.into());
            (program.clone().into_os_string(), argv)
        }
        _ => ("/bin/sh".into(), vec!["-c".into(), command.into()]),
    }
}

/// Say once per process, on stderr, that `--ambient` could not use the login shell and
/// `/bin/sh` runs instead (the startup banner says it too; this covers a `$SHELL` that
/// changed or vanished since).
fn note_ambient_fallback(shell: &crate::ambient_shell::AmbientShell) {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if matches!(shell, crate::ambient_shell::AmbientShell::Fallback { .. })
        && !SAID.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        tracing::warn!("--ambient: {}", shell.describe());
    }
}

/// Build the host-shell child command, stripping newt's whole control plane
/// (authority switches, newt's own secrets, config redirects —
/// [`strip_child_authority_env`]) so
/// none can flow into the child and re-assert authority the session did not
/// grant it or leak newt's credentials (#8 / step-7.1a, invariant 9). The child
/// inherits the rest of the environment (the Yolo lane's explicit ambient-
/// authority grant). Own session and process group (`setsid`) + `kill_on_drop`.
/// `kill_on_drop` kills only the direct child: on unix the whole group is
/// killed by [`supervise_host_child`]'s drop guard on every exit but a normal
/// finish, and on Windows the ambient-Brush route's job object kills the tree
/// (the cmd route kills only `cmd.exe`).
pub(super) fn host_shell_command(
    route: ShellRoute,
    fallback: bool,
    cmd: &str,
    cwd: &str,
) -> std::io::Result<tokio::process::Command> {
    let executable = if route == ShellRoute::AmbientBrush {
        std::env::current_exe()?
    } else {
        std::path::PathBuf::new()
    };
    host_shell_command_at(route, fallback, cmd, cwd, &executable)
}

fn host_shell_command_at(
    route: ShellRoute,
    fallback: bool,
    cmd: &str,
    cwd: &str,
    executable: &std::path::Path,
) -> std::io::Result<tokio::process::Command> {
    use std::ffi::OsStr;
    use std::process::Stdio;
    // #3493: a test build never hands the host shell a forge call.
    #[cfg(test)]
    if let Some(reason) = super::forge_guard::refusal(cmd, cwd) {
        return Err(std::io::Error::other(reason));
    }
    let runner = crate::ambient_brush::runner_path(executable);
    let (program, flag): (&OsStr, &str) = match route {
        ShellRoute::Cmd => (OsStr::new("cmd"), "/C"),
        ShellRoute::AmbientBrush => (runner.as_os_str(), ""),
        ShellRoute::BashSh => (OsStr::new(if fallback { "sh" } else { "bash" }), "-c"),
        ShellRoute::Bridled(_) => {
            return Err(std::io::Error::other(
                "bridled route cannot construct an ambient child",
            ))
        }
    };
    // `--ambient` (#978): the operator's login shell. Every other posture builds exactly
    // the argv it always did.
    let login =
        (route == ShellRoute::BashSh && crate::launch_authority::current().ambient()).then(|| {
            let shell = crate::ambient_shell::AmbientShell::resolve_host();
            note_ambient_fallback(&shell);
            bash_sh_argv(&shell, fallback, cmd)
        });
    let program = login.as_ref().map_or(program, |(p, _)| p.as_os_str());
    let mut c = tokio::process::Command::new(program);
    if let Some((_, args)) = &login {
        c.args(args);
    } else if route != ShellRoute::AmbientBrush {
        c.arg(flag);
    }
    if route == ShellRoute::AmbientBrush {
        let mut paths = vec![crate::ambient_brush::tools_dir(executable)];
        // Windows PATH uses semicolons, not a POSIX export prefix. Preserve
        // the operator's virtualenv using the native executable directory.
        if let Some(venv) = active_venv() {
            paths.push(std::path::Path::new(&venv).join(if cfg!(windows) {
                "Scripts"
            } else {
                "bin"
            }));
            c.env("VIRTUAL_ENV", venv);
        }
        if let Some(path) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&path));
        }
        let path = std::env::join_paths(paths).map_err(std::io::Error::other)?;
        c.env("PATH", path);
    } else if login.is_some() {
        // Already in the argv above.
    } else if route == ShellRoute::BashSh {
        c.arg(crate::ambient_shell::with_posix_command_discovery(cmd));
    } else {
        c.arg(cmd);
    }
    c.envs(super::publication::host_credit_env());
    c.current_dir(cwd)
        .stdin(if route == ShellRoute::AmbientBrush {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // A new SESSION, not just a process group (#3005): `process_group(0)` leaves the child
    // in the terminal's session as a background group, so an interactive shell
    // (`--ambient`'s `bash -l -i`) or a `/dev/tty` prompt (git, ssh) is stopped by SIGTTIN
    // and the call hangs to the wall. The session leader's pgid is still its pid, so the
    // group kill (#2882) is unchanged.
    #[cfg(not(windows))]
    // SAFETY: `setsid` is async-signal-safe and touches no memory the parent shares.
    unsafe {
        c.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    strip_child_authority_env(&mut c);
    // #3755: the unconfined host (Yolo) shell is the one that ran `git rebase
    // --continue` and hung on `vi` — it never goes through sandbox_git_env. Pin
    // the no-op editor here so a git command it runs can never open an interactive
    // editor, without touching newt's own process env. A tool command has no
    // controlling terminal — ambient or not — so this runs for every host-shell
    // child, including the operator's `--ambient` login shell (#978), where the
    // same `vi` fallback would still hang to the wall.
    c.envs(crate::git_hardening::git_editor_env());
    Ok(c)
}

/// Kills the child's process group when dropped, unless [`Self::disarm`]ed by
/// a normal finish. It owns the wall, a failed pipe read, and the tool future
/// being dropped on a user interrupt, so none of those leaves the in-group
/// descendants running (#2882). It is sound only while the group leader is
/// unreaped: [`supervise_host_child`] reaps the leader as its last step and
/// disarms in that same step, so the pgid it kills cannot have been reused.
/// Descendants that leave the group are out of its reach.
#[cfg(not(windows))]
struct KillGroupOnDrop<K: FnOnce()>(Option<K>);

#[cfg(not(windows))]
impl<K: FnOnce()> KillGroupOnDrop<K> {
    fn disarm(mut self) {
        self.0 = None;
    }
}

#[cfg(not(windows))]
impl<K: FnOnce()> Drop for KillGroupOnDrop<K> {
    fn drop(&mut self) {
        if let Some(kill_tree) = self.0.take() {
            kill_tree();
        }
    }
}

/// The host-shell supervisor, behind a seam the unit tier can drive without
/// spawning (#2882): `wait` resolves to the child's exit code, `kill_tree`
/// kills the child's whole process group, and the two readers are its pipes.
/// Every exit but a normal finish kills the group ([`KillGroupOnDrop`]). The
/// pipes are drained before `wait` is polled, so the leader stays unreaped
/// (and its pgid reserved) for as long as the guard can fire. On the wall's
/// expiry the output already drained is KEPT, so the model sees what ran
/// before the kill. `quiet_bash` keeps bash's job-control notice out of the
/// live stderr (#3997). The caller removes it from the returned stderr.
#[cfg(not(windows))]
pub(super) async fn supervise_host_child<W, K, O, E>(
    wait: W,
    kill_tree: K,
    stdout: O,
    stderr: E,
    live: Option<std::sync::Arc<LiveOutputRelay>>,
    timeout: std::time::Duration,
    quiet_bash: bool,
) -> std::io::Result<HostShellRun>
where
    W: std::future::Future<Output = std::io::Result<i64>>,
    K: FnOnce(),
    O: tokio::io::AsyncRead + Unpin,
    E: tokio::io::AsyncRead + Unpin,
{
    let guard = KillGroupOnDrop(Some(kill_tree));
    let mut out = Vec::new();
    let mut err = Vec::new();
    // Drain both pipes BEFORE reaping the leader. An unreaped (zombie) leader
    // is still a member of its group, so its pgid cannot be reused while the
    // guard is armed; reaping it first and killing later could signal an
    // unrelated group that took the number. `wait` is polled only once the
    // pipes close, and the guard disarms in the same step that reaps.
    let completed = async {
        tokio::try_join!(
            drain_host_pipe(
                stdout,
                &mut out,
                live.clone(),
                crate::agentic::LiveOutputStream::Stdout,
                None,
            ),
            drain_host_pipe(
                stderr,
                &mut err,
                live,
                crate::agentic::LiveOutputStream::Stderr,
                quiet_bash.then(Default::default),
            ),
        )?;
        wait.await
    };
    // Bound so `completed` (which borrows the buffers) drops before they are
    // read back, whether it finished or the wall fired.
    let result = tokio::time::timeout(timeout, completed).await;
    match result {
        Ok(Ok(exit_code)) => {
            guard.disarm();
            Ok(HostShellRun {
                exit_code,
                stdout: out,
                stderr: err,
                timed_out: false,
            })
        }
        // The guard kills the group as it drops on return.
        Ok(Err(e)) => Err(e),
        Err(_elapsed) => {
            // `kill_on_drop` kills only the direct child; descendants in its
            // group would survive as orphans. Kill the whole group (#2882).
            drop(guard);
            if !err.is_empty() && !err.ends_with(b"\n") {
                err.push(b'\n');
            }
            err.extend_from_slice(
                format!(
                    "command exceeded {}s host-shell timeout and was killed\n",
                    timeout.as_secs()
                )
                .as_bytes(),
            );
            Ok(HostShellRun {
                exit_code: 124,
                stdout: out,
                stderr: err,
                timed_out: true,
            })
        }
    }
}

#[cfg(not(windows))]
pub(super) async fn host_shell_output_with_timeout(
    route: ShellRoute,
    cmd: &str,
    cwd: &str,
    live: Option<std::sync::Arc<LiveOutputRelay>>,
    timeout: std::time::Duration,
) -> std::io::Result<HostShellRun> {
    // `--ambient`: an interactive bash with no terminal announces itself on stderr
    // every time; that is noise in the model's view and in the live view, not the
    // command's output.
    let quiet_bash = route == ShellRoute::BashSh && crate::launch_authority::current().ambient();
    let mut run = host_shell_output_raw(route, cmd, cwd, live, timeout, quiet_bash).await?;
    if quiet_bash {
        run.stderr = crate::ambient_shell::strip_interactive_noise(&run.stderr);
    }
    Ok(run)
}

#[cfg(not(windows))]
async fn host_shell_output_raw(
    route: ShellRoute,
    cmd: &str,
    cwd: &str,
    live: Option<std::sync::Arc<LiveOutputRelay>>,
    timeout: std::time::Duration,
    quiet_bash: bool,
) -> std::io::Result<HostShellRun> {
    async fn run_one(
        mut child: tokio::process::Child,
        live: Option<std::sync::Arc<LiveOutputRelay>>,
        timeout: std::time::Duration,
        quiet_bash: bool,
    ) -> std::io::Result<HostShellRun> {
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("host shell stdout was not piped"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| std::io::Error::other("host shell stderr was not piped"))?;
        // The child leads its own process group (`setsid`), so its
        // pid is the pgid every descendant inherits.
        let pgid = child.id();
        let wait = async {
            let status = child.wait().await?;
            Ok(status.code().unwrap_or(-1) as i64)
        };
        let kill_tree = move || {
            #[cfg(unix)]
            if let Some(pgid) = pgid {
                crate::confined_exec::kill_process_group(pgid);
            }
            #[cfg(not(unix))]
            let _ = pgid;
        };
        supervise_host_child(wait, kill_tree, stdout, stderr, live, timeout, quiet_bash).await
    }

    match host_shell_command(route, false, cmd, cwd)?.spawn() {
        Ok(child) => run_one(child, live, timeout, quiet_bash).await,
        Err(e) if route == ShellRoute::BashSh && e.kind() == std::io::ErrorKind::NotFound => {
            // `--ambient`: the login shell file exists but cannot start (a missing
            // interpreter). The call runs `/bin/sh` (still POSIX, like the guidance) and says so.
            let ambient = crate::launch_authority::current().ambient()
                && matches!(
                    crate::ambient_shell::AmbientShell::resolve_host(),
                    crate::ambient_shell::AmbientShell::Login { .. }
                );
            let mut run = run_one(
                host_shell_command(route, true, cmd, cwd)?.spawn()?,
                live,
                timeout,
                quiet_bash,
            )
            .await?;
            if ambient {
                tracing::warn!("--ambient: the login shell could not be started; using /bin/sh");
                run.stderr.extend_from_slice(
                    b"[newt: --ambient could not start your login shell; this command ran under /bin/sh -c]\n",
                );
            }
            Ok(run)
        }
        Err(e) => Err(e),
    }
}

/// Windows ambient selection: supervised Brush by default, cmd on explicit
/// opt-out. Both use the existing command wall and live output drain.
#[cfg(windows)]
pub(super) async fn host_shell_output(
    route: ShellRoute,
    cmd: &str,
    cwd: &str,
    live: Option<std::sync::Arc<LiveOutputRelay>>,
    command_budget: crate::RunCommandBudget,
) -> std::io::Result<HostShellRun> {
    host_shell_output_with_timeout(route, cmd, cwd, live, host_exec_timeout(command_budget)).await
}

#[cfg(windows)]
pub(super) async fn host_shell_output_with_timeout(
    route: ShellRoute,
    cmd: &str,
    cwd: &str,
    live: Option<std::sync::Arc<LiveOutputRelay>>,
    timeout: std::time::Duration,
) -> std::io::Result<HostShellRun> {
    let cmd_builder = host_shell_command(route, false, cmd, cwd)?;
    supervise_windows_shell(
        cmd_builder,
        (route == ShellRoute::AmbientBrush).then_some(cmd),
        live,
        timeout,
    )
    .await
}

#[cfg(windows)]
async fn supervise_windows_shell(
    mut cmd_builder: tokio::process::Command,
    script: Option<&str>,
    live: Option<std::sync::Arc<LiveOutputRelay>>,
    timeout: std::time::Duration,
) -> std::io::Result<HostShellRun> {
    use tokio::io::AsyncWriteExt;
    let mut child = cmd_builder.spawn()?;
    // The runner waits on stdin. No command can start before job assignment.
    // Closing this non-inherited handle kills the entire tree on every exit,
    // including timeout and future cancellation. Refuse if assignment fails.
    let _job = if script.is_some() {
        Some(
            crate::confined_exec::WindowsJob::for_process(
                child
                    .raw_handle()
                    .ok_or_else(|| std::io::Error::other("missing child handle"))?,
            )
            .ok_or_else(|| std::io::Error::other("cannot supervise ambient Brush process tree"))?,
        )
    } else {
        None
    };
    let mut stdin = child.stdin.take();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("host shell stdout was not piped"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| std::io::Error::other("host shell stderr was not piped"))?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let completed = async {
        if let Some(script) = script {
            let mut input = stdin
                .take()
                .ok_or_else(|| std::io::Error::other("Brush stdin was not piped"))?;
            let encoded = serde_json::to_vec(script).map_err(std::io::Error::other)?;
            input.write_all(&encoded).await?;
            input.shutdown().await?;
            drop(input);
        }
        let (status, (), ()) = tokio::try_join!(
            child.wait(),
            drain_host_pipe(
                stdout,
                &mut out,
                live.clone(),
                crate::agentic::LiveOutputStream::Stdout,
                None,
            ),
            drain_host_pipe(
                stderr,
                &mut err,
                live,
                crate::agentic::LiveOutputStream::Stderr,
                None,
            ),
        )?;
        Ok::<_, std::io::Error>(status)
    };
    let result = tokio::time::timeout(timeout, completed).await;
    match result {
        Ok(Ok(status)) => Ok(HostShellRun {
            exit_code: status.code().unwrap_or(-1) as i64,
            stdout: out,
            stderr: err,
            timed_out: false,
        }),
        Ok(Err(e)) => Err(e),
        Err(_elapsed) => {
            if !err.is_empty() && !err.ends_with(b"\n") {
                err.extend_from_slice(b"\r\n");
            }
            err.extend_from_slice(
                format!(
                    "command exceeded {}s host-shell timeout and was killed\r\n",
                    timeout.as_secs()
                )
                .as_bytes(),
            );
            Ok(HostShellRun {
                exit_code: 124,
                stdout: out,
                stderr: err,
                timed_out: true,
            })
        }
    }
}

/// Whether a confined-shell envelope carries the STRUCTURED `denied: true`
/// flag — the leash's machine-readable signal that the brush interceptor
/// refused an exec / open inside the free-form command. Reads the structured
/// field agent-bridle emits; it does NOT parse stdout/stderr (the old stderr
/// string-match was fragile — a command that merely *printed* a denial-like
/// phrase could be misread, and any wording drift would silently break
/// detection).
pub(super) fn envelope_denied(envelope: &serde_json::Value) -> bool {
    envelope
        .get("denied")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// Build a human-readable denial message from the envelope's structured
/// `denials: [{ kind, target, reason }]` list, joining each entry's `reason`.
/// Falls back to a generic message when the list is missing or empty.
#[cfg(any(test, feature = "confine"))]
pub(super) fn envelope_denial_reason(envelope: &serde_json::Value) -> String {
    let reasons: Vec<String> = envelope
        .get("denials")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|d| d.get("reason").and_then(serde_json::Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if reasons.is_empty() {
        "denied: the capability leash refused an operation".to_string()
    } else {
        reasons.join("; ")
    }
}

/// The standard `run_command` capability-denial result, composed EXACTLY ONCE:
/// a single `capability denied: <bare reason>. <recovery hint>` for the model.
///
/// #775 (§2.5): the model-facing message is ONE clean level. Two earlier defects
/// are removed:
///
/// 1. The bare denial `reason` (a full sentence from the leash, e.g.
///    `exec of "export" is not within the granted authority`) is NO LONGER
///    stuffed into the old `print_denied` bare `'{target}'` slot. Doing so produced
///    the garbled `capability denied: exec does not permit '<whole reason
///    sentence> - add it via …>'` — a denial sentence nested inside another.
///    That notice path received only the BARE command target, matching its
///    `{axis} does not permit '{target}'` contract (the same shape the fs path
///    uses via [`super::denied_fs_result`]).
/// 2. The stale `extra_exec` config hint is gone from the model-facing message.
///    #721 superseded "edit your `[tui.permissions]` config" with the
///    model-actionable [`denial_recovery_hint`] (`request_permissions`), so the
///    model now sees the bare reason once plus that hint — never a config edit
///    it cannot perform mid-turn.
///
/// The #263 prompt path still falls back here on deny (and on a second denial
/// after a re-execution).
#[cfg(any(test, feature = "confine"))]
pub(super) fn denied_run_command_result(envelope: &serde_json::Value, _color: bool) -> String {
    let recovery = denial_recovery_hints(envelope)
        .map(|hints| hints.join(" "))
        .unwrap_or_else(|| {
            "No actionable capability grant is identified. Take a different approach within your current authority.".into()
        });
    format!(
        "capability denied: {}. {}",
        envelope_denial_reason(envelope),
        recovery
    )
}

/// #2759: use only trusted denial metadata, never output or a generic Denied
/// outcome. An actual blocked write outranks any exec misses in the same batch.
#[cfg(any(test, feature = "confine"))]
pub(super) fn worktree_denial_notice(
    adopted: Option<&crate::worktree_adoption::AdoptedWorktree>,
    envelope: &serde_json::Value,
    cwd: &str,
) -> Option<String> {
    let policy = adopted?;
    if !envelope_denied(envelope) {
        return None;
    }
    envelope
        .get("denials")?
        .as_array()?
        .iter()
        .any(|denial| {
            let write = match denial.get("kind").and_then(serde_json::Value::as_str) {
                Some("fs_write") => true,
                Some("open") => {
                    denial
                        .get("reason")
                        .and_then(serde_json::Value::as_str)
                        .and_then(open_denial_axis)
                        == Some("fs_write")
                }
                _ => false,
            };
            write
                && denial
                    .get("target")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|path| {
                        !path.is_empty()
                            // A Windows canonical prefix contains '?', which
                            // is syntax rather than a filename wildcard.
                            && !std::path::Path::new(path).components().any(|component| {
                                matches!(component, std::path::Component::Normal(part)
                                    if part.to_string_lossy().contains(['*', '?', '[']))
                            })
                            && policy.blocked(&std::path::Path::new(cwd).join(path))
                    })
        })
        .then(|| policy.notice())
}

/// Preserve each grantable denial's axis and target. A structural or opaque
/// refusal makes the batch ungrantable; never guess an axis or join targets.
///
/// #2629: agent-bridle's structured kinds are `exec` / `open` / `net`
/// (`DenialKind`, agent-bridle-core's `envelope.rs`) — there is no `fs_write` kind on the
/// wire. A refused shell redirect or `source` arrives as `open`, and dropping
/// it as ungrantable left the model with no target to ask for, so it probed
/// (the touch/mkdir loops of #2631). The axis is read from the LEASH's own
/// reason ([`open_denial_axis`]); the target brush hands the interceptor is
/// already the absolute path. Neither comes from the child's output (#2633).
#[cfg(any(test, feature = "confine"))]
pub(super) fn denial_recovery_hints(envelope: &serde_json::Value) -> Option<Vec<String>> {
    let denials = envelope
        .get("denials")?
        .as_array()
        .filter(|rows| !rows.is_empty())?;
    denials
        .iter()
        .map(|denial| {
            let kind = denial.get("kind")?.as_str()?;
            let reason = denial.get("reason").and_then(serde_json::Value::as_str);
            if reason.is_some_and(is_structural_refusal) {
                return None;
            }
            let target = denial
                .get("target")?
                .as_str()
                .filter(|target| !target.trim().is_empty())?;
            let axis = match kind {
                "exec" | "fs_read" | "fs_write" | "net" => kind,
                // Brush hands the interceptor the absolute path, but the
                // safe-subset engine's pre-check records the redirect literal
                // as typed (relative) or a glob pattern. A grant of either is
                // inserted verbatim and never covers the retry — the loop
                // change (#2629) exists to remove — so fail closed to the
                // no-grant text. Same absolute-only rule as
                // `declared_filesystem_requests`.
                "open"
                    if std::path::Path::new(target).is_absolute()
                        && !target.contains(['*', '?', '[']) =>
                {
                    open_denial_axis(reason?)?
                }
                _ => return None,
            };
            Some(denial_recovery_hint(axis, target))
        })
        .collect()
}

/// The fs axis an `open` denial refused on, as the leash itself states it.
/// The recorded reason is `ToolError`'s Display, `denied: ` + the message
/// `ToolContext::check_path` (agent-bridle-core's `context.rs`) wrote: `"{op} of {path}
/// (resolved {canon}) is not within the granted fs_{op} scope"`, or `"{op} of
/// {path:?} denied: cannot canonicalize (…)"` when no ancestor resolves; `op`
/// is `read` or `write`. This is the leash's structured `reason` field, not
/// child stderr — but it IS text matching on a library-generated string, not
/// a typed field: bridle's `Denial` is `{kind, target, reason}` and carries no
/// axis for `open` (agent-bridle-core's `envelope.rs`). Kept as narrow as that string
/// allows: the VERB decides, because it precedes the model's own path text;
/// the suffix, when present, must agree (a path spelled `…/fs_write…` in a
/// read refusal must not steer the axis). Anything else (`/dev/fd`
/// reservations, the fail-closed no-caveats default, a cancelled run) names
/// no axis and stays ungrantable. If bridle ever exposes the axis as a field,
/// read that and delete this.
#[cfg(any(test, feature = "confine"))]
fn open_denial_axis(reason: &str) -> Option<&'static str> {
    let reason = reason.strip_prefix("denied: ").unwrap_or(reason);
    let reason = reason.trim_end_matches('.');
    let (axis, other) = if reason.starts_with("write of ") {
        ("fs_write", "fs_read")
    } else if reason.starts_with("read of ") {
        ("fs_read", "fs_write")
    } else {
        return None;
    };
    (!reason.ends_with(&format!("is not within the granted {other} scope"))).then_some(axis)
}

/// #2274 — absence must never be ambiguous.
///
/// A binary the carried userland does not carry used to reach the model as
/// `error: command exited 127` wrapped around brush's own `command not found:
/// X`, which is indistinguishable from a broken machine. That ambiguity is why
/// the confined profile read as flakiness for six months instead of as policy.
///
/// Three states hide behind that one rendering, and the right next move differs
/// in each, so the model must be able to tell them apart:
///
/// | state | envelope | remedy |
/// |---|---|---|
/// | denied by a grant | `denied:true` + `denials[kind=exec]`, exit 126 | ask for the grant |
/// | not carried, on the host | exit 127, no denials, host PATH resolves | build authority for project validation, or direct `exec:<abs path>` |
/// | not on this host at all | exit 127, no denials, host PATH misses | no grant can help |
///
/// Discrimination is STRUCTURED — the exit code plus the `denials` array — the
/// same rule [`envelope_denied`] follows, and for the same reason: a command
/// that merely *prints* a denial-like phrase must not be misread. Exit 127 is
/// brush's `CommandNotFound`; a refusal the interceptor actually made carries
/// `denials` and is exit 126, so it is excluded here and left to
/// [`denied_run_command_result`].
///
/// An absence also needs brush to NAME the program it could not find (#2315).
/// A 127 it did not attribute (a `make` recipe, a test harness returning 127)
/// is a check failing on its own terms: refusing it as an absence would route
/// a repairable failure to the no-edit-can-help guidance.
///
/// Returns `None` for anything that is not an absence, leaving ordinary output
/// and ordinary failures untouched.
///
/// Only newt can answer the last row. brush runs behind the fence, where a PATH
/// probe would be answering about the fence rather than about the host; newt's
/// own process is never Landlocked, so it can resolve the real host PATH and
/// separate "installed, but not reachable from in here" from "not installed".
#[cfg(any(test, feature = "confine"))]
pub(crate) fn absent_binary_refusal(
    envelope: &serde_json::Value,
    exec: &newt_policy::caveats::Scope<String>,
) -> Option<String> {
    // 127 = brush's `ExecutionExitCode::NotFound`: the program was never
    // resolved, so the interceptor was never consulted.
    if envelope
        .get("exit_code")
        .and_then(serde_json::Value::as_i64)
        != Some(127)
    {
        return None;
    }
    absent_program_note(envelope, exec)
}

/// The absence message for the program brush named in `command not found: X`,
/// whatever the envelope's exit code. `None` for a structured denial.
///
/// #2629 round 3: `prog` comes from the CHILD's own stderr, which a permitted
/// script can forge — print `command not found: /usr/bin/git` and exit
/// whatever code it likes. The renderer this replaces resolved that name on
/// the host and, when found, pasted the resolved absolute path into an
/// "ask the operator for exec:<abs>" recommendation. The host lookup proves
/// the PATH exists; it proves nothing about what the confined child actually
/// ran, so the child's own chosen text was picking which host path the
/// operator got coached to authorize. The lookup still selects which of the
/// two generic sentences below applies (a real distinction for
/// [`run_command_result_is_denial`]'s grant-gap classification), but its
/// resolved path is never interpolated into either one. Only a trusted,
/// invocation-bound refusal (the leash's `denials`) may name a target.
#[cfg(any(test, feature = "confine"))]
fn absent_program_note(
    envelope: &serde_json::Value,
    exec: &newt_policy::caveats::Scope<String>,
) -> Option<String> {
    // A structured refusal is a DENIAL, not an absence. Relabelling one as the
    // other would send the model to the wrong remedy.
    if structured_denials_present(envelope) {
        return None;
    }

    let prog = named_program(envelope, "command not found: ")?.to_string();
    let granted = granted_host_binaries(exec);

    // The host probe only picks WHICH generic sentence applies; its resolved
    // path is deliberately discarded, never rendered.
    Some(if host_path_lookup(&prog).is_some() {
        format!(
            "error: {prog}: {ABSENT_BINARY_MARKER}.\n  \
             granted host binaries: {granted}\n  \
             For project compiler/test validation, if lifecycle is advertised, prefer lifecycle action=build \
             for the appropriate project phase: it requests explicit offline build authority.\n  \
             The shell's own report named this program; that text is not trusted evidence of what the \
             confined child actually ran, so no specific path is named here. If direct execution would \
             genuinely help, ask the operator via request_permissions rather than guessing a target; do \
             not retry a declined grant."
        )
    } else {
        // Deliberately NO grant coaching here: granting exec for a binary that
        // is not installed is a no-op, and teaching the model to ask for one is
        // exactly the futile loop the denial journal exists to detect.
        format!(
            "error: {prog}: {ABSENT_BINARY_MARKER}, and {NOT_ON_HOST_MARKER}.\n  \
             granted host binaries: {granted}\n  \
             no grant can supply it - install it on the host, or use a carried tool."
        )
    })
}

/// The phrase every absent-binary refusal carries. The loop's exec-denial
/// accounting uses this shared marker to distinguish a requestable host-binary
/// grant from a binary that is not installed, without prescribing a repair.
pub(crate) const ABSENT_BINARY_MARKER: &str = "not in this profile's carried userland";

/// The suffix that separates "absent here but installed on the host" (a grant
/// gap) from "not installed at all" (no grant can help). One constant, for the
/// same renderer/classifier drift reason as [`ABSENT_BINARY_MARKER`] (#2304).
pub(crate) const NOT_ON_HOST_MARKER: &str = "not installed on this host";

/// Whether the envelope carries a structured refusal: the leash's `denied`
/// flag or a non-empty `denials` array. Every "is this an absence / an
/// unstructured failure?" classifier runs this first, so none of them can
/// relabel a refusal the interceptor actually made.
#[cfg(any(test, feature = "confine"))]
fn structured_denials_present(envelope: &serde_json::Value) -> bool {
    envelope_denied(envelope)
        || envelope
            .get("denials")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|d| !d.is_empty())
}

/// #2273 → #2629 round 2: exit 126 with no structured denial stays an
/// UNSTRUCTURED failure.
///
/// brush exits 126 when it found a program but could not execute it. Behind
/// the fence that is either the KERNEL refusing an exec the interceptor had
/// admitted (`~/.cargo/bin` outside the read roots is #2273's own transcript)
/// or an ordinary shell failure (a missing execute bit, a script without a
/// shebang) — and the envelope cannot tell the two apart, because a kernel
/// refusal is never recorded in `denials` (that seam is #2421). The renderer
/// this replaces tried to tell them apart anyway: it took the program from
/// brush's `failed to execute command '<x>'` stderr line (else the leading
/// argv token), resolved it on the host, and when the path lay outside the
/// read grant asserted `capability denied` and named the grant to ask for.
/// Every one of those inputs is child-controlled — a permitted script can
/// print that exact line and `exit 126` — so the denial and its target came
/// from text the model, or whatever it ran, had chosen. That is the trust
/// boundary [`envelope_denied`] holds (#2633), and a host existence or mode
/// check authenticates neither the failed invocation nor a refusal.
///
/// So the note says only what the envelope proves: a refusal MAY have
/// happened, the target and axis are unknown, and no grant is named. The
/// child's own output stays in front of it, and the outcome is the envelope's
/// own (`Failed`), not `Denied`. The one thing that mints a target is the
/// leash's structured `denials`, which [`denied_run_command_result`] renders
/// before this is reached.
#[cfg(any(test, feature = "confine"))]
pub(super) fn unstructured_exit_126_note(envelope: &serde_json::Value) -> Option<&'static str> {
    (envelope
        .get("exit_code")
        .and_then(serde_json::Value::as_i64)
        == Some(126)
        && !structured_denials_present(envelope))
    .then_some(UNSTRUCTURED_EXIT_126_NOTE)
}

/// Appended to an exit-126 result that carries no structured denial. Spells
/// out none of newt's denial vocabulary (`capability denied`, `does not
/// permit`, `not within the granted authority`), none of the OS's
/// (`permission denied`), and never the name of the grant tool, so
/// `run_command_result_is_denial` grounds a denial claim only on what the
/// CHILD printed and no consumer can read a grant request out of this note.
#[cfg(any(test, feature = "confine"))]
pub(crate) const UNSTRUCTURED_EXIT_126_NOTE: &str = "\n(exit 126: the shell found a command but \
    could not execute it. No structured denial was recorded, so whether the sandbox refused it is \
    unknown, and so are the path and the axis it would have refused on; a missing execute bit or \
    a script without a shebang exits 126 as well. Nothing here names a grant to ask for: do not \
    infer one from the text above. Check the file's mode and interpreter line first; if both are \
    right, report exactly what was run to the operator rather than guessing a grant.)";

/// Which program brush failed on, as brush names it in its own error:
/// `command not found: X` for 127. That is the authoritative answer for a
/// compound command, where the leading token (`cd newt-core && cargo test`)
/// is not the one that failed (#2304). The LAST occurrence wins: the exit
/// status belongs to the command that ran last. `None` when brush named
/// nothing, because an unnamed 127 is not an absence (#2315).
///
/// Reading stderr is acceptable HERE and not in [`envelope_denied`] because
/// the one caller is already fenced behind the structured exit-127-and-no-
/// denials test and the text it picks is an ABSENCE advisory, not a refusal:
/// `envelope_denied` decides whether authority was refused; this only picks
/// which program the advisory is about. The exit-126 path stopped reading it
/// (#2629 round 2): there the name would have chosen a grant TARGET, and a
/// target comes only from the leash's structured `denials`, never from text
/// the child controls.
#[cfg(any(test, feature = "confine"))]
fn named_program<'a>(envelope: &'a serde_json::Value, marker: &str) -> Option<&'a str> {
    envelope
        .get("stderr")
        .and_then(serde_json::Value::as_str)
        .and_then(|stderr| stderr.rfind(marker).map(|at| &stderr[at + marker.len()..]))
        .and_then(|rest| rest.split(['\'', '\n']).next())
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

/// F32/#2537, PR #2577 round 3 (Shawn): when the confined shell is about to
/// run a bare `git …` command in the session's OWN repository on a
/// non-default branch, widen the caveats passed to THIS ONE dispatch with
/// kernel WRITE on the worktree's own gitdir and the common `objects/`
/// directory (`own_gitdir_shell_write_grant` — round 3 narrowed the grant to
/// exactly those two directories; round 4 bound it to the identity resolved
/// at session start rather than a live re-resolve, see that function's doc
/// comment). This unblocks a confined-shell `git add` under the real kernel
/// fence (a file-level Landlock rule cannot carry the
/// `MAKE_REG`/`REFER`/`REMOVE_FILE` rights `index.lock` create+rename and
/// object insertion need — a directory rule can).
/// The incoming session must already permit writing the workspace root.
/// A cached repository identity alone cannot authorize metadata writes for a
/// read-only session or a grant limited to another path or an individual file.
///
/// Deliberately scoped to a SIMPLE `git` invocation, not folded into the
/// session `fs_write` scope: `write_file`/`edit_file` on git metadata stay
/// refused (`git_hardening::apply_cli_fs_grants` never grants this), and a shell
/// `git commit` is refused outright before reaching here
/// (`git_words::requests_commit_support`), so this widening never needs to
/// cover a ref move — `refuse_if_default_branch` in `newt-git` is what
/// prevents that, at the one place a commit can actually land. A compound
/// command (`git add && rm -rf /`) is not "leading program `git`" in the
/// sense that matters here either way — it still runs through the confined
/// engine, which gates each spawn on these SAME (possibly widened) caveats,
/// so a second program in the pipeline gets the same widened `fs_write` too;
/// that is the accepted trade-off Shawn signed off on (a confined-shell
/// `rm -rf <common>/objects` becomes possible on a non-default branch — see
/// `RESULT-dec2-own-gitdir.md`), not an oversight.
///
/// Git has its own workspace grant. Ordinary shell dispatch never uses the
/// command text to add permissions to a grant.
pub(super) fn dispatch_caveats_for_git_shell(
    cmd: &str,
    workspace: &str,
    caveats: &newt_policy::caveats::Caveats,
) -> newt_policy::caveats::Caveats {
    if leading_program(cmd) != Some("git")
        || !newt_policy::caveats::permits_path(&caveats.fs_write, workspace)
    {
        return caveats.clone();
    }
    // Round 4, Blocker 1: NOT `own_gitdir_grants` — that re-resolves via a
    // live `rev-parse`, which follows model-writable pointers (the workspace
    // `.git` gitlink, `<gitdir>/commondir`). This bounds the write grant to
    // the identity cached at session start.
    let write = crate::git_hardening::own_gitdir_shell_write_grant(std::path::Path::new(workspace));
    if write.is_empty() {
        return caveats.clone();
    }
    // Real git ALWAYS tries to read the system config (`/etc/gitconfig`),
    // regardless of repo/branch — not just on a host that happens to have
    // one. Landlock's base read allowlist does not include it (CI caught
    // this: a Landlock-confined `git add` on a runner that ships
    // `/etc/gitconfig` failed with "unknown error occurred while reading
    // the configuration files", exit 128 — this environment's sandbox
    // silently worked only because it has no such file). One extra,
    // non-secret, well-known system path, granted only on this ONE widened
    // dispatch, same as the write grant above.
    // Reuse grant normalization: a main checkout already covers its .git
    // and objects roots. Emitting them again fails stable-anchor validation.
    let grants: Vec<_> = write
        .into_iter()
        .map(|path| (DenialKind::FsWrite, path))
        .chain(std::iter::once((
            DenialKind::FsRead,
            "/etc/gitconfig".into(),
        )))
        .collect();
    newt_policy::widen_caveats(caveats, &grants)
}

/// The leading program of `cmd`: `FOO=bar prog ...` - an env assignment is not
/// the program.
pub(super) fn leading_program(cmd: &str) -> Option<&str> {
    cmd.split_ascii_whitespace().find(|tok| !tok.contains('='))
}

/// Normalize existing grants without selecting any authority from source.
#[cfg(any(test, feature = "confine"))]
fn dispatch_caveats_for_command(caveats: &crate::Caveats) -> crate::Caveats {
    let mut widened = caveats.clone();
    // A child cannot enforce individual host names. Narrow only its copy to
    // `net:none`. Linux can enforce that grant in combination with the
    // shell's network policy (`confined_exec::runtime_sandbox_policy`)
    // and macOS can enforce it with Seatbelt. Other axes can still refuse
    // admission. Keep the session grant for in-process checks.
    widened.net = newt_policy::caveats::spawn_net_scope(&widened.net);
    if let newt_policy::caveats::Scope::Only(exec) = &mut widened.exec {
        let mut reach = crate::confined_exec::developer_exec_twins(exec.iter());
        reach.extend(crate::confined_exec::exec_grant_companions(exec.iter()));
        exec.extend(reach);
    }
    widened
}

/// The exec grants in force, for the refusal's second line. Naming what IS
/// granted turns "no" into a question the operator can answer in one line.
#[cfg(any(test, feature = "confine"))]
fn granted_host_binaries(exec: &newt_policy::caveats::Scope<String>) -> String {
    match exec {
        newt_policy::caveats::Scope::All => "(unrestricted)".to_string(),
        newt_policy::caveats::Scope::Only(set) if set.is_empty() => "(none)".to_string(),
        newt_policy::caveats::Scope::Only(set) => set
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// Resolve `prog` against the REAL host PATH.
///
/// Sound because newt's own process is never Landlocked - the fence is applied
/// on the spawning thread immediately before the child starts (agent-bridle's
/// `ConfinedCommand::spawn_authorized`), never to newt itself. This therefore
/// answers "is it installed on this host", which is exactly the question the
/// confined child cannot answer about itself.
fn host_path_lookup(prog: &str) -> Option<String> {
    #[cfg(test)]
    if let Some(program) = super::command_probe::with_io(|_| prog.to_owned()) {
        return Some(program);
    }
    fn executable(p: &std::path::Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        }
        #[cfg(not(unix))]
        {
            p.is_file()
        }
    }

    // An explicit path is already the answer; PATH is not consulted for it.
    if prog.contains('/') || prog.contains('\\') {
        return executable(std::path::Path::new(prog)).then(|| prog.to_string());
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(prog))
        .find(|cand| executable(cand))
        .map(|p| p.display().to_string())
}

/// #3276: external dispatchers cannot report their child's kernel exec denial
/// through Brush. Refuse known missing children before dispatch using the same
/// envelope as Brush, so the existing prompt/retry and recovery text apply.
#[cfg(feature = "confine")]
fn descendant_exec_denial(
    source: &str,
    caveats: &newt_policy::caveats::Caveats,
    resolve: impl Fn(&str) -> Option<String>,
) -> Option<serde_json::Value> {
    use newt_policy::caveats::CaveatsExt as _;
    if matches!(caveats.exec, newt_policy::caveats::Scope::All) {
        return None;
    }
    let mut denials = std::collections::BTreeMap::new();
    for program in crate::shell_inspect::known_delegated_programs(source) {
        let target = resolve(&program).unwrap_or_else(|| program.clone());
        if caveats.permits_exec(&program)
            || caveats.permits_exec(&target)
            || std::path::Path::new(&target)
                .file_name()
                .and_then(|p| p.to_str())
                .is_some_and(|name| caveats.permits_exec(name))
        {
            continue;
        }
        denials.entry(target.clone()).or_insert_with(|| serde_json::json!({
            "kind": "exec", "target": target,
            "reason": format!("descendant exec of {program:?} is not within the granted authority; no command ran")
        }));
    }
    (!denials.is_empty()).then(|| {
        serde_json::json!({
            "denied": true, "denials": denials.into_values().collect::<Vec<_>>(),
            "exit_code": 126, "stdout": "", "stderr": ""
        })
    })
}

/// The standard `run_command` success path: return stdout/stderr, or `(exit N)`
/// when the command produced no output. Factored verbatim so
/// the #263 re-execution path shares one formatter with the first dispatch.
pub(super) fn shell_envelope_output(
    envelope: &serde_json::Value,
    tool_output_lines: usize,
    color: bool,
    tool_offload: bool,
    spill_store: Option<&dyn SpillStore>,
    presentation: Option<&mut dyn ToolPresentation>,
) -> String {
    shell_envelope_output_with_view(
        envelope,
        None,
        tool_output_lines,
        color,
        tool_offload,
        spill_store,
        presentation,
    )
}

/// Keep the captured envelope intact when the caller selects a smaller view.
/// Retention and model-budget capping share the normal command-output path.
pub(super) fn shell_envelope_output_with_view(
    envelope: &serde_json::Value,
    view: Option<&str>,
    _tool_output_lines: usize,
    _color: bool,
    tool_offload: bool,
    spill_store: Option<&dyn SpillStore>,
    presentation: Option<&mut dyn ToolPresentation>,
) -> String {
    let mut presentation = presentation;
    if let Some(presentation) = presentation.as_deref_mut() {
        presentation.execution_result(envelope);
    }
    let stdout = envelope
        .get("stdout")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let stderr = envelope
        .get("stderr")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let truncated_streams = match (
        envelope
            .get("stdout_truncated")
            .and_then(serde_json::Value::as_bool)
            == Some(true),
        envelope
            .get("stderr_truncated")
            .and_then(serde_json::Value::as_bool)
            == Some(true),
    ) {
        (true, true) => Some("stdout and stderr"),
        (true, false) => Some("stdout"),
        (false, true) => Some("stderr"),
        (false, false) => None,
    };
    let capture_notice = truncated_streams
        .map(|streams| format!("[{streams} capture truncated; omitted bytes are unavailable]"));
    let annotate_capture = |text: &str| match &capture_notice {
        Some(notice) => format!("{notice}\n{text}"),
        None => text.to_owned(),
    };
    let out = annotate_capture(&format!("{stdout}{stderr}"));
    let selected = view.map(annotate_capture);
    let view = selected.as_deref().unwrap_or(&out);
    let selected_view = view != out;
    // #1969: the exit code decides success, not the shape of the output.
    //
    // This used to be consulted ONLY when the output was empty, so every
    // command that failed LOUDLY — which is every failing compile — returned
    // a non-empty string with no failure marker and was classified by
    // `tool_result_ok`'s prefix test as a success. Three consumers read that
    // one bit: the turn's `ToolEvent` ledger, `RepeatCallGuard` (which
    // memoizes a `Failure` only for `!ok`, so the per-run steer never fired
    // on a repeated failing build), and `loop_watch::repeated_failure`.
    //
    // The marker is a prefix rather than a suffix because that is what
    // `tool_result_ok` reads, and it names the code because "it failed" with
    // no evidence is the claim this repo keeps refusing to accept elsewhere.
    // The diagnostics follow it untouched — the model still needs them.
    let code = envelope
        .get("exit_code")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(-1);
    let mark_failure = |payload: String| {
        if code == 0 {
            payload
        } else {
            format!("error: command exited {code}\n{payload}")
        }
    };
    if out.trim().is_empty() {
        // A failing command that printed nothing needs no second rendering of
        // its own code: the marker already carries it.
        return if code == 0 {
            format!("(exit {code})")
        } else {
            format!("error: command exited {code}")
        };
    }
    {
        // The terminal follows the selected output before the model-facing
        // token cap or spill teaser is applied.
        if let Some(presentation) = presentation {
            presentation.override_result(view.to_owned());
        }
        // #726/#945: the MODEL-facing payload is capped by the shared TOKEN
        // budget using head+tail. When tool_offload is on, spill the FULL
        // redacted output before capping so the true tail and elided middle stay
        // recoverable via memory_fetch("spill:<id>") and grep.
        //
        // The spill decision sizes with the SAME conservative estimator the cap
        // uses (via `should_spill_full_output` → `cap_estimator`, not the 4 c/t
        // context default) — otherwise output between the conservative cap
        // (3 c/t) and the looser default (4 c/t) gets head/tail-truncated by the
        // cap yet judged "under budget" by the spill gate, so its elided middle
        // is never spilled and becomes unrecoverable. One shared owner keeps
        // "will the cap truncate?" and "should we spill?" from ever diverging.
        let max_tokens = max_output_tokens();
        let est = output_budget::cap_estimator();
        let should_spill = (tool_offload && selected_view)
            || output_budget::should_spill_full_output(
                out.len(),
                out.chars().count(),
                max_tokens,
                tool_offload,
            );
        let mut capped = if should_spill {
            match spill_store {
                Some(store) => {
                    let (id, redacted) = content_spill::store_redacted_full(
                        &out,
                        Some("run_command".to_string()),
                        store,
                    );
                    let redacted = if selected_view {
                        crate::redact::redact_secrets(view)
                    } else {
                        redacted
                    };
                    let teaser_tokens = est
                        .tokens_for_chars(content_spill::TOOL_RESULT_SPILL_CAP.saturating_sub(512));
                    match id {
                        // Committed: cap with the `spill:<id>` retrieval handle.
                        Some(id) => cap_model_output_with_handle(
                            &redacted,
                            max_tokens.min(teaser_tokens),
                            output_head_tokens(),
                            Some(&id),
                        ),
                        // Commit failed: fail closed — cap the redacted output with
                        // NO handle rather than promise a `spill:<id>` that resolves
                        // to nothing (BHV-SPILL-001).
                        None => cap_model_output(&redacted, max_tokens),
                    }
                }
                None => cap_model_output(view, max_tokens),
            }
        } else {
            cap_model_output(view, max_tokens)
        };
        // A tiny or tail-only presentation budget cannot erase the fact that
        // capture itself was incomplete. The retained source also carries it.
        if let Some(notice) = &capture_notice {
            if !capped.contains(notice) {
                capped.push('\n');
                capped.push_str(notice);
            }
        }
        // #898: if this command's output carries a forge "open a pull/merge
        // request" URL (git prints it on push of a new branch), append an
        // explicit next-step hint so the model opens the PR instead of stalling.
        // Detected from the UNcapped output so a long push log can't truncate the
        // URL away, and appended AFTER the cap so the hint always survives.
        mark_failure(match pr_creation_url(view) {
            Some(url) => format!("{capped}{}", pr_next_step_hint(url)),
            None => capped,
        })
    }
}

/// #898: the forge "open a pull/merge request" URL that git prints on `push` of
/// a new branch — GitHub `…/pull/new/<branch>` (or a `…/compare/…` link) and
/// GitLab `…/merge_requests/new…`. Returned so [`shell_envelope_output`] can
/// append a next-step hint: models routinely push and then stall instead of
/// opening the PR (issue #898). Scans whitespace-split tokens because git emits
/// the URL on its own `remote:`-prefixed line.
pub(super) fn pr_creation_url(output: &str) -> Option<&str> {
    output.split_whitespace().find(|tok| {
        tok.starts_with("https://")
            && (tok.contains("/pull/new/")
                || tok.contains("/merge_requests/new")
                || tok.contains("/compare/"))
    })
}

/// The next-step hint appended after a push whose output carries a PR-creation
/// URL (#898). Names the concrete `gh` command AND the tool boundary — the
/// embedded `git` tool cannot push or open PRs — so the model proceeds through
/// run_command + `gh` instead of looping back to the pushless git tool.
fn pr_next_step_hint(url: &str) -> String {
    format!(
        "\n\n[{agent}] A branch was pushed. To open a pull request now, call \
         run_command with `gh pr create --fill` (the `gh` CLI is available; the \
         `git` tool cannot push or open PRs). Or open this URL: {url}",
        agent = crate::build_info::agent_name()
    )
}

/// Lift a confined-shell denial envelope into promptable #263 requests.
///
/// Returns `Some` only when EVERY structured denial entry is an `exec` kind
/// with a non-empty target — the case the human can meaningfully grant (the
/// exact executable target). Any other kind
/// (e.g. an `open` refused inside the shell) keeps the standard denial — which
/// since #2629 names the fs axis and exact path to ask for (see
/// [`open_denial_axis`]); prompting the operator for an `open` is a separate
/// change.
/// #1150: a STRUCTURAL refusal is a can't, not a may-not — the confined shell
/// engine cannot interpret the construct (`$(...)`, backgrounding `&`, heredocs,
/// fd duplication), so NO grant unlocks it. Offering "allow once / session /
/// always" for one is a grant→denial contradiction that destroys trust in the
/// whole permission loop (the operator grants, the engine denies anyway). We
/// detect it by the stable markers agent-bridle's `Refusal::Display` emits, so
/// these fall through to the plain denial (which already names the --yolo
/// escape) with no grant menu.
#[cfg(any(test, feature = "confine"))]
fn is_structural_refusal(reason: &str) -> bool {
    reason.contains("refused by design:")
        || reason.contains("dynamic construct the confined shell")
        || reason.contains("not yet supported by the confined shell")
}

#[cfg(any(test, feature = "confine"))]
pub(super) fn exec_denial_requests(envelope: &serde_json::Value) -> Option<Vec<PermissionRequest>> {
    exec_denial_requests_with(envelope, std::path::Path::is_file)
}

/// #3780. A one-shot grant for Apple's locator cannot run the actual
/// Git. Show the operator the resolved image, never a bare name or a
/// second implicit grant. Leave the original denial in the journal.
#[cfg(all(feature = "confine", target_os = "macos"))]
fn git_approval_requests(mut requests: Vec<PermissionRequest>) -> Vec<PermissionRequest> {
    for request in requests.iter_mut().filter(|r| r.kind == DenialKind::Exec) {
        if let Some(image) = crate::native_git_broker::git_approval_image(&request.target) {
            request.target = image;
            request.reason = "Run the selected developer tool for /usr/bin/git".into();
        }
    }
    requests
}

/// Is `target` a path at which no program exists? A grant of it cannot make it
/// run, so no operator is ever asked for one. A bare name is resolved at exec
/// time and is never "missing" here. `is_file` is the filesystem, injected.
pub(super) fn names_a_missing_program(
    target: &str,
    is_file: impl Fn(&std::path::Path) -> bool,
) -> bool {
    let path = std::path::Path::new(target);
    path.is_absolute() && !is_file(path)
}

/// [`exec_denial_requests`] with the filesystem injected.
#[cfg(any(test, feature = "confine"))]
pub(super) fn exec_denial_requests_with(
    envelope: &serde_json::Value,
    is_file: impl Fn(&std::path::Path) -> bool,
) -> Option<Vec<PermissionRequest>> {
    let denials = envelope.get("denials")?.as_array()?;
    if denials.is_empty() {
        return None;
    }
    let mut requests = Vec::with_capacity(denials.len());
    for d in denials {
        if d.get("kind")?.as_str()? != "exec" {
            return None;
        }
        // A structural refusal anywhere in the batch: grants are meaningless,
        // so surface the plain denial for the whole call (#1150).
        if d.get("reason")
            .and_then(serde_json::Value::as_str)
            .is_some_and(is_structural_refusal)
        {
            return None;
        }
        let target = d.get("target")?.as_str().filter(|t| !t.is_empty())?;
        if names_a_missing_program(target, &is_file) {
            return None;
        }
        requests.push(PermissionRequest {
            tool: "run_command".to_string(),
            kind: DenialKind::Exec,
            target: target.to_string(),
            reason: d
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            harness_bound: false,
        });
    }
    Some(requests)
}

/// #905: lift a confined-shell NET denial envelope into promptable #263 requests
/// — the `net`-axis sibling of [`exec_denial_requests`]. agent-bridle #196
/// surfaces a refused CONNECT host as `Denial { kind: "net", target: <host> }`
/// (with `denied: true`), so when the operator's `net` allow-list refuses a host
/// the shell reached (e.g. `git push` to `github.com`), this turns each into a
/// `PermissionRequest { kind: Net, target: host }` the gate can prompt per-host.
///
/// Returns `Some` only when EVERY denial is a `net` kind with a non-empty host
/// target — the case a grant is meaningful (add the host to the net allow-list).
/// A mixed or non-net batch returns `None` and keeps the standard denial.
#[cfg(any(test, feature = "confine"))]
pub(super) fn net_denial_requests(envelope: &serde_json::Value) -> Option<Vec<PermissionRequest>> {
    let denials = envelope.get("denials")?.as_array()?;
    if denials.is_empty() {
        return None;
    }
    let mut requests = Vec::with_capacity(denials.len());
    for d in denials {
        if d.get("kind")?.as_str()? != "net" {
            return None;
        }
        let host = d.get("target")?.as_str().filter(|t| !t.is_empty())?;
        requests.push(PermissionRequest {
            tool: "run_command".to_string(),
            kind: DenialKind::Net,
            target: host.to_string(),
            reason: d
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            harness_bound: false,
        });
    }
    Some(requests)
}

#[cfg(test)]
#[cfg(feature = "confine")]
mod bridle_registry_tests {
    use super::*;

    /// `run_command`'s registry holds the shell tool and nothing else. It also
    /// registered bridle's `web_fetch`, which nothing dispatched through it (the one
    /// dispatch names `"shell"`); `web_fetch` is `crate::web_fetch` (#3160).
    #[test]
    fn bridle_registry_registers_only_the_shell_tool() {
        let registry = bridle_registry(
            crate::ShellEngine::SafeSubset,
            ShellFence::ordinary(),
            None,
            std::time::Duration::from_secs(1),
            Vec::new(),
            None,
            None,
        );
        assert_eq!(registry.tool_names(), ["shell"]);
    }
}

#[cfg(test)]
mod dispatch_caveats_tests {
    use super::*;
    use newt_policy::caveats::{Caveats, CountBound, Scope};

    #[cfg(feature = "confine")]
    #[test]
    fn descendant_exec_3276_honors_exact_paths_and_deduplicates_denials() {
        let mut caveats = base("workspace");
        caveats.exec = Scope::only(["find".into(), "xargs".into(), "/tools/wc".into()]);
        let source = "find . -exec wc -l {} +; xargs wc -l";
        assert!(descendant_exec_denial(source, &caveats, |_| Some("/tools/wc".into())).is_none());
        let denied =
            descendant_exec_denial(source, &caveats, |_| Some("/other/wc".into())).unwrap();
        assert_eq!(denied["denials"].as_array().unwrap().len(), 1);
        assert_eq!(denied["denials"][0]["target"], "/other/wc");
        caveats.exec = Scope::only(["find".into(), "xargs".into(), "wc".into()]);
        assert!(descendant_exec_denial(source, &caveats, |_| Some("/other/wc".into())).is_none());
        assert!(descendant_exec_denial("xargs /tools/wc", &caveats, |_| None).is_none());
    }

    #[cfg(feature = "confine")]
    #[test]
    fn descendant_exec_3276_batches_missing_dispatcher_and_child() {
        let denied =
            descendant_exec_denial("xargs wc -l", &base("workspace"), |p| Some(p.into())).unwrap();
        let targets: Vec<_> = exec_denial_requests(&denied)
            .unwrap()
            .into_iter()
            .map(|r| r.target)
            .collect();
        assert_eq!(targets, ["wc", "xargs"]);
    }

    fn base(ws: &str) -> Caveats {
        Caveats {
            fs_read: Scope::only([ws.to_string()]),
            fs_write: Scope::only([ws.to_string()]),
            exec: Scope::only(["cargo".to_string()]),
            net: Scope::none(),
            max_calls: CountBound::Unlimited,
            valid_for_generation: Scope::All,
        }
    }

    /// #3778. Ordinary dispatch derives its filesystem limits from the held
    /// grant alone. Reading the command here used to add toolchain roots.
    #[test]
    fn build_text_does_not_add_toolchain_reads() {
        let normalize: fn(&Caveats) -> Caveats = dispatch_caveats_for_command;
        let mut held = base("/ws");
        for permitted in ["cargo", "make", "just", "ls"] {
            held.exec = Scope::only([permitted.to_string()]);
            let ordinary = normalize(&held);
            assert_eq!(ordinary.fs_read, held.fs_read);
            assert_eq!(ordinary.fs_write, held.fs_write);
        }
    }

    /// #2596 round 3: a session with a host-scoped `net` grant (e.g.
    /// `[tui.permissions] net = ["api.example.com"]`) must not L3-BOUND-refuse
    /// an ordinary shell dispatch under agent-bridle 0.8 — the whole spawn
    /// used to fail closed because `Scope::Only(_)` is `Unknown` to every
    /// backend's admission check. The dispatch caveats narrow `net` to
    /// `none`, which the sandbox policy can bind on Linux.
    #[test]
    fn a_host_scoped_net_grant_is_narrowed_to_none_for_the_dispatch() {
        let mut caveats = base("/ws");
        caveats.net = newt_policy::caveats::Scope::only(["api.example.com".to_string()]);
        let widened = dispatch_caveats_for_command(&caveats);
        assert_eq!(
            widened.net,
            newt_policy::caveats::Scope::none(),
            "a host-scoped net grant cannot be bound by a spawn backend and \
             must be narrowed, not passed through as an Unknown scope"
        );
    }

    /// `dispatch_caveats_for_command` clones the session — the caller's
    /// original `Caveats` must never be mutated by the dispatch.
    #[test]
    fn dispatch_caveats_for_command_does_not_mutate_session() {
        let mut original = base("/ws");
        original.net = newt_policy::caveats::Scope::only(["api.example.com".to_string()]);
        let original_net = original.net.clone();
        let _ = dispatch_caveats_for_command(&original);
        assert_eq!(
            original.net, original_net,
            "session caveats must not be mutated by dispatch"
        );
    }

    /// `Scope::All` (unrestricted) and `Scope::none()` (already bindable) must
    /// pass through the dispatch narrowing unchanged — narrowing only ever
    /// tightens a non-empty host list, never widens `All`.
    #[test]
    fn all_and_none_net_scopes_pass_through_the_dispatch_unchanged() {
        let mut all_caveats = base("/ws");
        all_caveats.net = newt_policy::caveats::Scope::All;
        let widened = dispatch_caveats_for_command(&all_caveats);
        assert_eq!(widened.net, newt_policy::caveats::Scope::All);

        let mut none_caveats = base("/ws");
        none_caveats.net = newt_policy::caveats::Scope::none();
        let widened = dispatch_caveats_for_command(&none_caveats);
        assert_eq!(widened.net, newt_policy::caveats::Scope::none());
    }
}

#[cfg(all(windows, feature = "test-util"))]
pub(crate) async fn test_windows_ambient_dispatch(
    executable: &std::path::Path,
    cmd: &str,
    cwd: &str,
    windows_cmd: bool,
    timeout: std::time::Duration,
) -> std::io::Result<serde_json::Value> {
    let route = select_shell_route(
        true,
        false,
        false,
        true,
        true,
        windows_cmd,
        crate::ambient_brush::runner_available(executable),
        crate::ShellEngine::SafeSubset,
    );
    let command = host_shell_command_at(route, false, cmd, cwd, executable)?;
    let run = supervise_windows_shell(
        command,
        (route == ShellRoute::AmbientBrush).then_some(cmd),
        None,
        timeout,
    )
    .await?;
    Ok(
        serde_json::json!({"exit_code":run.exit_code,"stdout":decode_shell_stream(&run.stdout),"stderr":decode_shell_stream(&run.stderr),"timed_out":run.timed_out}),
    )
}

#[cfg(test)]
mod ambient_runner_tests {
    use super::*;

    /// #2776/#2789: a core consumer must launch the adjacent dedicated runner,
    /// never re-execute its own (possibly server) binary as an interpreter.
    #[test]
    fn windows_2776_non_cli_consumer_selects_dedicated_runner() {
        let root = tempfile::tempdir().unwrap();
        let host = root.path().join("embedding-server.exe");
        let runner = root.path().join("tools").join(format!(
            "newt-ambient-brush{}",
            std::env::consts::EXE_SUFFIX
        ));
        std::fs::create_dir(runner.parent().unwrap()).unwrap();
        std::fs::write(&runner, b"fixture").unwrap();
        let command =
            host_shell_command_at(ShellRoute::AmbientBrush, false, "echo hello", ".", &host)
                .unwrap();
        assert_eq!(command.as_std().get_program(), runner.as_os_str());
        assert_eq!(command.as_std().get_args().count(), 0);
    }

    /// #3755: the host (Yolo) shell is the exact route that ran `git rebase
    /// --continue` and hung on `vi`. It inherits newt's process env directly
    /// (it never goes through `sandbox_git_env`), so it must carry the no-op
    /// editors itself; `get_envs` reports only vars set on this Command, so an
    /// ambient `GIT_EDITOR` in the parent would not show. Pins a non-ambient
    /// (agent) authority so the ambient exclusion below does not make it flaky.
    #[test]
    fn host_shell_carries_no_op_editors() {
        let _pin = crate::launch_authority::ScopedAuthority::new(true, true);
        let command = host_shell_command(ShellRoute::BashSh, false, "true", "/tmp").unwrap();
        let env: std::collections::BTreeMap<String, String> = command
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| {
                v.as_ref().map(|v| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();
        assert_eq!(env.get("GIT_EDITOR"), Some(&"true".to_string()));
        assert_eq!(
            env.get("GIT_SEQUENCE_EDITOR"),
            Some(&"true".to_string()),
            "the sequencer editor (rebase/checkout/am) must also be pinned"
        );
    }

    /// #3755: a tool command never has a controlling terminal — ambient or not. The
    /// operator's `--ambient` login shell (#978) still runs under a detached session,
    /// so git's `vi` fallback (or an operator-set editor) would hang `git rebase
    /// --continue` to the wall there too. So the ambient route carries the same
    /// no-op editors as the agent's Yolo lane.
    // `ScopedAuthority::ambient` is not built on Windows, whose ambient route is
    // a separate runner.
    #[cfg(not(windows))]
    #[test]
    fn host_shell_ambient_carries_no_op_editors() {
        let _pin = crate::launch_authority::ScopedAuthority::ambient();
        let command = host_shell_command(ShellRoute::BashSh, false, "true", "/tmp").unwrap();
        let env: std::collections::BTreeMap<String, String> = command
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| {
                v.as_ref().map(|v| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();
        assert_eq!(env.get("GIT_EDITOR"), Some(&"true".to_string()));
        assert_eq!(
            env.get("GIT_SEQUENCE_EDITOR"),
            Some(&"true".to_string()),
            "the sequencer editor (rebase/checkout/am) must also be pinned"
        );
    }
}

#[cfg(test)]
mod missing_ambient_runner_tests {
    use super::*;
    /// #2789: missing carried runner restores cmd with matching dialect and
    /// one notice, without changing any of the authority route clamps.
    #[test]
    fn windows_2776_missing_runner_falls_back_with_one_notice() {
        let root = tempfile::tempdir().unwrap();
        let host = root.path().join("not-the-cli.exe");
        // A similarly named sibling outside tools/ is never a candidate.
        std::fs::write(
            root.path().join(format!(
                "newt-ambient-brush{}",
                std::env::consts::EXE_SUFFIX
            )),
            b"wrong directory",
        )
        .unwrap();
        let available = crate::ambient_brush::runner_available(&host);
        assert!(!available);
        let route = select_shell_route(
            true,
            false,
            false,
            true,
            true,
            false,
            available,
            crate::ShellEngine::SafeSubset,
        );
        assert_eq!(route, ShellRoute::Cmd);
        assert!(route.sentence().contains("cmd.exe /C"));
        let child = host_shell_command_at(route, false, "echo hello", ".", &host).unwrap();
        assert_eq!(child.as_std().get_program(), "cmd");
        let shown = std::sync::atomic::AtomicBool::new(false);
        assert_eq!(
            missing_runner_notice(route, true, &shown),
            None,
            "explicit opt-out is silent"
        );
        assert_eq!(
            missing_runner_notice(route, false, &shown),
            Some("carried brush not installed; using cmd")
        );
        assert_eq!(missing_runner_notice(route, false, &shown), None);
        for (bypass, broker, lease, floor) in [
            (false, false, false, true),
            (true, true, false, true),
            (true, false, true, true),
            (true, false, false, false),
        ] {
            let route = select_shell_route(
                bypass,
                broker,
                lease,
                floor,
                true,
                false,
                available,
                crate::ShellEngine::SafeSubset,
            );
            assert!(matches!(route, ShellRoute::Bridled(_)));
            assert_eq!(
                missing_runner_notice(route, false, &std::sync::atomic::AtomicBool::new(false)),
                None
            );
        }
    }
}

#[cfg(test)]
mod carried_tools_path_tests {
    use super::*;
    use std::io;
    use std::path::{Path, PathBuf};

    /// A filesystem of `dirs`, in which each `(link, real)` pair is a symlink.
    fn lookup<'a>(
        dirs: &'a [&'a str],
        links: &'a [(&'a str, &'a str)],
    ) -> (
        impl Fn(&Path) -> io::Result<PathBuf> + 'a,
        impl Fn(&Path) -> bool + 'a,
    ) {
        let canonicalize =
            move |path: &Path| match links.iter().find(|(link, _)| Path::new(link) == path) {
                Some((_, real)) => Ok(PathBuf::from(real)),
                None => Err(io::Error::from(io::ErrorKind::NotFound)),
            };
        let is_dir = move |path: &Path| dirs.iter().any(|dir| Path::new(dir) == path);
        (canonicalize, is_dir)
    }

    /// #3151: the carried tools come after the venv and the operator's explicit roots, so
    /// an explicit root keeps precedence over the pack, and every input is optional.
    #[test]
    fn the_carried_tools_follow_the_venv_and_the_explicit_roots() {
        let tools = Path::new("/opt/newt/tools");
        assert_eq!(
            exec_path_dirs(Some("/v"), Some("/a::/b"), Some(tools)),
            ["/v/bin", "/a", "/b", "/opt/newt/tools"]
        );
        assert_eq!(exec_path_dirs(None, None, Some(tools)), ["/opt/newt/tools"]);
        assert_eq!(exec_path_dirs(Some("/v"), None, None), ["/v/bin"]);
        assert!(exec_path_dirs(None, None, None).is_empty());
    }

    /// #3151: the host shell exports the pack like any other PATH entry, so a host with
    /// only a pack still gets its `export PATH`, in the same order and quoting.
    #[test]
    fn the_host_shell_exports_the_pack_after_the_venv_and_the_explicit_roots() {
        let tools = Path::new("/opt/newt/tools");
        assert_eq!(
            venv_prefix(None, None, Some(tools)).as_deref(),
            Some("export PATH='/opt/newt/tools':\"$PATH\"; ")
        );
        assert_eq!(
            venv_prefix(Some("/v"), Some("/a"), Some(tools)).as_deref(),
            Some(
                "export VIRTUAL_ENV='/v'; export PATH='/v/bin':'/a':'/opt/newt/tools':\"$PATH\"; "
            )
        );
        assert_eq!(
            venv_prefix(Some("/v"), None, None).as_deref(),
            Some("export VIRTUAL_ENV='/v'; export PATH='/v/bin':\"$PATH\"; ")
        );
        assert_eq!(venv_prefix(None, None, None), None, "no input, no prefix");
        assert_eq!(
            venv_prefix(None, Some(""), None),
            None,
            "an empty root list exports nothing"
        );
    }

    /// #3151: a directory named `tools` beside the executable is the pack; one elsewhere,
    /// or none, is not.
    #[cfg(unix)]
    #[test]
    fn the_pack_is_a_tools_directory_beside_the_executable() {
        let executable = Path::new("/opt/newt/bin/newt");
        let (canonicalize, is_dir) = lookup(&[], &[]);
        assert_eq!(
            carried_tools_dir_beside(executable, canonicalize, is_dir),
            None
        );
        let (canonicalize, is_dir) = lookup(&["/opt/newt/tools"], &[]);
        assert_eq!(
            carried_tools_dir_beside(executable, canonicalize, is_dir),
            None,
            "a tools directory one level up is not beside the executable"
        );
        let (canonicalize, is_dir) = lookup(&["/opt/newt/bin/tools"], &[]);
        assert_eq!(
            carried_tools_dir_beside(executable, canonicalize, is_dir),
            Some(PathBuf::from("/opt/newt/bin/tools"))
        );
    }

    /// #3151: Homebrew links `newt` into a shared `bin` and keeps `tools` in the keg, and
    /// macOS reports the link's own path for `current_exe`, so the pack is found only by
    /// looking through the link to the real file.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_executable_finds_the_pack_beside_the_real_file() {
        let link = Path::new("/shared/bin/newt");
        let (canonicalize, is_dir) = lookup(
            &["/keg/bin/tools"],
            &[("/shared/bin/newt", "/keg/bin/newt")],
        );
        assert_eq!(
            carried_tools_dir_beside(link, canonicalize, is_dir),
            Some(PathBuf::from("/keg/bin/tools"))
        );
        // Without the link resolved, the lookup beside the link finds nothing.
        let (canonicalize, is_dir) = lookup(&["/keg/bin/tools"], &[]);
        assert_eq!(carried_tools_dir_beside(link, canonicalize, is_dir), None);
    }

    /// #3151: a relative `tools` would resolve against the model-writable working
    /// directory, so an executable path that stays relative never has a pack.
    #[test]
    fn a_relative_tools_directory_is_never_the_pack() {
        let (canonicalize, is_dir) = lookup(&["tools"], &[]);
        assert_eq!(
            carried_tools_dir_beside(Path::new("newt"), canonicalize, is_dir),
            None
        );
    }

    /// Grounds `a_symlinked_executable_finds_the_pack_beside_the_real_file`: macOS reports
    /// the link's own path for `current_exe`, so the real `canonicalize` is what must find
    /// the keg.
    #[cfg(unix)]
    #[test]
    #[ignore = "real filesystem and symlink; weekly/release real-resource tier"]
    fn a_real_symlinked_executable_finds_the_pack_in_its_keg() {
        let root = tempfile::tempdir().unwrap();
        let keg = root.path().join("keg/bin");
        let shared = root.path().join("shared/bin");
        std::fs::create_dir_all(keg.join("tools")).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(keg.join("newt"), b"").unwrap();
        std::os::unix::fs::symlink(keg.join("newt"), shared.join("newt")).unwrap();
        assert_eq!(
            carried_tools_dir_beside(&shared.join("newt"), real_path, Path::is_dir),
            Some(std::fs::canonicalize(keg.join("tools")).unwrap())
        );
    }
}

#[cfg(test)]
mod route_selection_tests {
    use super::{select_shell_route, ShellRoute};

    /// A folded command used to probe `<workspace>/~/projects/.checkouts`
    /// and report a missing directory that both ls and the file tools saw.
    /// On Windows the shell's slashes can differ from the native separators.
    #[tokio::test]
    async fn leading_cd_finds_the_hidden_directory_under_home() {
        use super::{existing_exec_cwd, resolve_exec_cwd, split_leading_cd};
        use crate::agentic::tools::disable_ocap_tests::{env_lock, EnvVar};
        let _lock = env_lock().await;
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("operator home");
        let workspace = home.join("projects");
        let target = workspace.join(".checkouts");
        std::fs::create_dir_all(&target).unwrap();
        let _home = EnvVar::set("HOME", home.to_str().unwrap());
        let _passthrough = EnvVar::set("NEWT_SHELL_ENV_PASSTHROUGH", "HOME");
        let expected = target.canonicalize().unwrap();
        for source in [
            "cd ~/projects/.checkouts && pwd",
            "cd ~//projects/.checkouts; pwd",
            "cd ~/projects/.checkouts&& pwd",
        ] {
            let (dir, command) = split_leading_cd(source);
            assert_eq!(command, "pwd", "{source}");
            assert_eq!(
                dir.as_deref().map(std::path::Path::new),
                Some(target.as_path()),
                "{source}"
            );
            let cwd = resolve_exec_cwd(workspace.to_str().unwrap(), dir.as_deref());
            assert_eq!(
                existing_exec_cwd(cwd.as_ref()).unwrap(),
                expected,
                "{source}"
            );
        }
        assert_eq!(
            std::path::Path::new(&split_leading_cd("cd ~ && pwd").0.unwrap()),
            home
        );

        // Quoting the tilde deliberately names a literal directory.
        for source in ["cd '~/projects' && pwd", "cd \"~/projects\" && pwd"] {
            assert_eq!(split_leading_cd(source).0.as_deref(), Some("~/projects"));
        }
        for source in [
            "cd ~other/projects && pwd",
            "cd ~/$name && pwd",
            "cd ~/a* && pwd",
        ] {
            assert_eq!(split_leading_cd(source), (None, source.to_owned()));
        }
        let _blocked = EnvVar::set("NEWT_SHELL_ENV_PASSTHROUGH", "USER");
        let command = "cd ~/projects && pwd";
        assert_eq!(split_leading_cd(command), (None, command.to_owned()));
    }

    #[test]
    fn bridled_is_selected_exactly_when_the_host_route_is_not_permitted() {
        for bypass in [false, true] {
            for broker in [false, true] {
                for lease in [false, true] {
                    for floor in [false, true] {
                        let route = select_shell_route(
                            bypass,
                            broker,
                            lease,
                            floor,
                            false,
                            false,
                            true,
                            crate::ShellEngine::SafeSubset,
                        );
                        assert_eq!(
                            matches!(route, ShellRoute::Bridled(_)),
                            !bypass || broker || lease || !floor,
                            "bypass={bypass}, broker={broker}, lease={lease}, floor={floor}",
                        );
                    }
                }
            }
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
