//! Isolated Git worktrees, verification and repository references for flock plans.

use std::path::{Path, PathBuf};

use newt_core::scope_grounding::definition_grep_pattern;
use newt_policy::caveats::Scope;
use newt_scheduler::{Edit, Workspace, WorkspaceFiles};

/// Infer the verification command for a repo at `dir`, in priority order:
/// a `justfile` → `just check`; a `Cargo.toml` → `cargo test`; a Python project
/// (`pyproject.toml` / `pytest.ini` / `tox.ini`) → `pytest -x`. Returns `None`
/// when none is found — the front door then **refuses** rather than running a
/// silent no-op "test" (a flock that never verified would be a false success).
pub fn infer_test_command(dir: &Path) -> Option<String> {
    let has = |name: &str| dir.join(name).exists();
    if has("justfile") || has("Justfile") {
        Some("just check".to_string())
    } else if has("Cargo.toml") {
        Some("cargo test".to_string())
    } else if has("pyproject.toml") || has("pytest.ini") || has("tox.ini") {
        Some("pytest -x".to_string())
    } else {
        None
    }
}

/// Formatting commands run in the worktree before
/// it commits, so a model quirk (e.g. a dropped trailing newline) doesn't bounce
/// off the gate's `fmt --check` (#880).
///
/// De-hard-coded: the toolchain → formatter mapping is DATA — composable
/// [`newt_core::tooling`] packs (built-in + `~/.newt/tooling/*.toml` drop-ins),
/// so a polyglot repo runs SEVERAL formatters and an unknown repo runs NONE. The
/// `NEWT_FLOCK_NORMALIZE` env override wins (a single command, or `none`/empty to
/// DISABLE) — configuration over convention.
pub fn flock_normalize_commands(dir: &Path) -> Vec<String> {
    match std::env::var("NEWT_FLOCK_NORMALIZE") {
        Ok(v) if v.trim().is_empty() || v.trim().eq_ignore_ascii_case("none") => Vec::new(),
        Ok(v) => vec![v],
        Err(_) => {
            newt_core::tooling::resolved_phase_commands(dir, newt_core::tooling::Phase::Format)
        }
    }
}

/// Run a repo-configured build / test / format command **confined** inside the
/// flock worktree (P4 / `p4-constrained-executor`). The command string comes from
/// the repo's tooling config (`resolved_phase_commands`) or the operator's
/// `--verify`, so it is attacker-influenced; it no longer runs as a raw `sh -c`.
///
/// Through [`ConstrainedExecutor`] the child starts env-EMPTY — only
/// `PATH`/`HOME`/`TMPDIR`/`CARGO_TARGET_DIR` are granted, no credentials or
/// authority switches (#8) — its writes are fenced to the worktree plus the flock
/// build infrastructure (the shared `CARGO_TARGET_DIR` and the operator's Cargo
/// cache; flock is an operator-run build context), its reads are the calibrated
/// toolchain/cache set (not `~/.ssh` etc.), its **network is denied** so nothing
/// exfiltrates (#9), and it **fails closed** off the kernel fence (#10). Returns
/// `(success, exit code, combined stdout+stderr)` or an `Err` describing the
/// refusal.
pub(crate) fn run_confined_build(
    worktree: &Path,
    base: &Path,
    cmd: &str,
) -> Result<(bool, Option<i32>, String), String> {
    use newt_core::confined_exec::{
        build_tool_caveats_with_writes, ConstrainedExecutor, ExecOrigin, ExecRequest, NetGrant,
    };
    let target = flock_shared_target_dir(base);
    let target_str = target.to_string_lossy().into_owned();
    // Both directories exist before the fenced child starts. Cargo creates a
    // missing target directory through a temporary sibling, which is outside
    // the write roots granted below, so the first build in a repository
    // failed with `Operation not permitted` on `<scratch>/flock-targetXXXXXX`.
    // The temp directory sits inside the target for the same reason, and so
    // that a build tool's temp files never land in the worktree, where the
    // step's diff would pick them up and the landing would commit them.
    let tmp = target.join("tmp");
    if let Err(error) = std::fs::create_dir_all(&tmp) {
        return Err(format!("creating {}: {error}", tmp.display()));
    }
    // Grant the shared flock target + the operator's Cargo cache as write roots so
    // incremental builds and the `~/.cargo/.package-cache` lock work. Both are
    // operator/build infrastructure, never repository-controlled paths.
    let mut extra_writes = vec![target_str.clone()];
    if let Some(cargo_home) = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")))
    {
        extra_writes.push(cargo_home.to_string_lossy().into_owned());
    }
    let mut caveats = build_tool_caveats_with_writes(worktree, &extra_writes);
    // A build reads back what it writes into its target directory. An extra
    // write root is not a read root (the Cargo cache must not be, it holds
    // `credentials.toml`), and the shared target sits beside the worktree, not
    // inside it, so without this rustc could not open its own metadata and
    // cargo could not reopen its build lock.
    if let newt_core::Scope::Only(reads) = &mut caveats.fs_read {
        reads.insert(target_str.clone());
    }

    let (program, args) = newt_core::agentic::build_check_argv(cmd);

    let mut req = ExecRequest::new(
        ExecOrigin::AgentInfluenced,
        program,
        args,
        worktree,
        caveats,
    )
    // Seccomp egress floor on the flock build/test child: the `net: none` caveat
    // already Landlock-denies TCP; `DenyAll` additionally closes UDP/DNS/raw, so
    // a hostile repo's `build.rs`/test cannot exfiltrate. Pure hardening — the
    // flock build already ran with no network (deps are pre-fetched under the
    // shared CARGO_TARGET_DIR / cargo cache), so nothing legitimate regresses.
    .with_build_git_reads(worktree)
    .net_grant(NetGrant::DenyAll)
    .env("CARGO_TARGET_DIR", &target_str)
    .env("TMPDIR", tmp.to_string_lossy());
    // Real HOME so cargo/tools find ~/.cargo (read via the calibrated set,
    // written via the grant above); nothing else credential-bearing is granted.
    if let Some(home) = std::env::var_os("HOME") {
        req = req.env("HOME", home.to_string_lossy());
    }
    if let Ok(path) = std::env::var("PATH") {
        req = req.env("PATH", path);
    }
    match ConstrainedExecutor::run(&req) {
        Ok(out) => Ok((
            out.success,
            out.code,
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )),
        Err(e) => Err(e.to_string()),
    }
}

/// Most lines [`WorktreeWorkspace::find_lines`] reads from one search.
const FOUND_CAP: usize = 20_000;

/// `git grep -z -n` output over `tree`, read as `(path, line number, line)`.
/// With `-z` a path is printed as it is, so one holding a colon reads true.
fn grep_found(tree: &str, out: &str) -> Vec<(String, usize, String)> {
    let prefix = format!("{tree}:");
    out.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\0');
            let path = fields.next()?.strip_prefix(&prefix)?;
            let number = fields.next()?.parse().ok()?;
            Some((path.to_string(), number, fields.next()?.to_string()))
        })
        .take(FOUND_CAP)
        .collect()
}

/// Run `git <args>` in `dir`, returning trimmed stdout on success.
///
/// Confused-deputy-safe (step-7.4): a flock worktree can hold hostile repo
/// content, so this routes through `hardened_git`, which disarms the git
/// config-gadget surface (`core.fsmonitor`, hooks, `diff.external`, pager, …).
/// Diff callers additionally pass `--no-ext-diff --no-textconv`.
pub(crate) fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    git_untrimmed(dir, args).map(|out| out.trim().to_string())
}

/// [`git`] with its output exactly as git wrote it: for `-z` output, where
/// a leading space belongs to the first path.
pub(crate) fn git_untrimmed(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = newt_core::git_hardening::hardened_git(dir, args)?.output()?;
    if !out.status.success() {
        anyhow::bail!(
            "git {} (status={}): {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Find definition sites with `git grep`. Paths are relative to the
/// repository root regardless of `repo_dir`, just like worktree edit
/// paths, so a scope derived here matches what the fence partitions on even
/// when planning from a subdir. `core.quotepath=false` keeps non-ASCII paths
/// raw instead of C-quoted (a quoted path would be an unusable fence entry).
/// (#812, #840)
pub(crate) fn def_sites_grep(repo_dir: &Path) -> impl Fn(&str) -> Vec<String> + '_ {
    move |sym: &str| -> Vec<String> {
        git(
            repo_dir,
            &[
                "-c",
                "core.quotepath=false",
                "grep",
                "--full-name",
                "-nE",
                "-e",
                &definition_grep_pattern(sym),
                "--",
                "*.rs",
            ],
        )
        .map(|s| s.lines().map(str::to_string).collect())
        .unwrap_or_default()
    }
}

/// A [`Workspace`] backed by an **isolated git worktree** under
/// `<base>/.scratch/worktrees/<id>/` (self-ignored, inside cwd so writes stay
/// within the fs confinement). Edits land in the worktree, never the live tree;
/// `run_test` shells the verification command there. `Drop` removes the worktree.
pub struct WorktreeWorkspace {
    files: WorkspaceFiles,
    cleanup_on_drop: bool,
    /// The original repo (where `git worktree` commands run).
    base: PathBuf,
    /// The isolated worktree path.
    worktree: PathBuf,
    /// The worktree's own git directory and the commit it was created at,
    /// both read once, right after git created it. See [`Self::git`].
    git_dir: String,
    base_commit: String,
    /// The verification command (e.g. `just check`).
    test_cmd: String,
}

impl WorktreeWorkspace {
    /// Create a detached worktree at `<base>/.scratch/worktrees/<id>` off
    /// `base_ref` (any git commit-ish — a sha, branch, or `HEAD`). `base` must be
    /// a git repo with at least one commit.
    pub fn create(base: &Path, id: &str, base_ref: &str, test_cmd: String) -> anyhow::Result<Self> {
        // #844: flock scratch (worktrees + the shared cargo target) lives under
        // `.scratch/`, which `ensure_scratch` self-ignores (`.scratch/.gitignore`
        // = `*`) so it is never committable — no more `.newt/flock-target` swept
        // into a commit by `git add -A`.
        let scratch = newt_core::scratch::ensure_scratch(base)?;
        let worktree = scratch.join("worktrees").join(id);
        if let Some(parent) = worktree.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // --detach: a free-floating checkout of the executor-supplied
        // `base_ref`, not a new branch.
        git(
            base,
            &[
                "worktree",
                "add",
                "--detach",
                worktree.to_str().unwrap_or_default(),
                base_ref,
            ],
        )?;
        // Read now, while nothing but git has written here.
        let git_dir = git(&worktree, &["rev-parse", "--absolute-git-dir"])?;
        let base_commit = git(&worktree, &["rev-parse", "HEAD"])?;
        Ok(Self {
            files: WorkspaceFiles::open(&worktree)?,
            cleanup_on_drop: true,
            base: base.to_path_buf(),
            worktree,
            git_dir,
            base_commit,
            test_cmd,
        })
    }

    /// A worktree that outlives this call, at `rev`: `branch` checked out
    /// when given (it must not be checked out anywhere else), detached
    /// otherwise. Made by [`create`](Self::create); nothing removes it but
    /// the caller, so it is not a step's workspace. Returns its path.
    pub fn create_kept(
        base: &Path,
        id: &str,
        rev: &str,
        branch: Option<&str>,
    ) -> anyhow::Result<PathBuf> {
        let ws = Self::create(base, id, rev, "true".to_string())?;
        if let Some(branch) = branch {
            // On failure `ws` drops, and its worktree goes with it.
            ws.git(&["checkout", "-q", branch])?;
        }
        let path = ws.worktree.clone();
        ws.keep();
        Ok(path)
    }

    /// Run `git <args>` on this worktree, against the git directory recorded
    /// when it was created and not the one `<worktree>/.git` names now.
    ///
    /// That file sits inside the worktree, where the code being built, and a
    /// member working there, may write. Followed, a rewritten pointer sends
    /// the host's own `git add`, `checkout -b` and `commit` to whatever
    /// repository it names: aimed at the operator's git directory, a landing
    /// moved the operator's `HEAD` off their branch and replaced their index.
    /// With the directory given, git reads no pointer at all.
    fn git(&self, args: &[&str]) -> anyhow::Result<String> {
        self.git_untrimmed(args).map(|out| out.trim().to_string())
    }

    fn git_untrimmed(&self, args: &[&str]) -> anyhow::Result<String> {
        let git_dir = format!("--git-dir={}", self.git_dir);
        let work_tree = format!("--work-tree={}", self.worktree.display());
        let mut pinned = vec![git_dir.as_str(), work_tree.as_str()];
        pinned.extend_from_slice(args);
        git_untrimmed(&self.worktree, &pinned)
    }

    /// The isolated worktree path (e.g. to show touched files relative to it).
    pub fn path(&self) -> &Path {
        &self.worktree
    }

    /// Stage everything in the worktree and name the result: git's id for the
    /// staged tree, and that tree's unified diff against the base (all edits
    /// incl. new files). The id is what [`commit_tree`](Self::commit_tree)
    /// lands, so a caller that judges the diff and then lands the id commits
    /// what it judged whatever is written to the worktree in between.
    ///
    /// # Errors
    /// When git cannot stage or read the worktree. A failed stage is an
    /// error and never the previous index's answer.
    pub fn snapshot(&self) -> anyhow::Result<(String, String)> {
        self.git(&["add", "-A"])?;
        let tree = self.git(&["write-tree"])?;
        // Against the commit the worktree was created at, and with every
        // submodule entry shown: the diff names all that the tree holds.
        let diff = self.git(&[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            "--cached",
            &self.base_commit,
        ])?;
        Ok((tree, diff))
    }

    /// Every path the staged tree changes against the base, as git names
    /// them: raw bytes (`-z`, so nothing is quoted), and a rename as its two
    /// paths (`--no-renames`). Read after [`snapshot`](Self::snapshot) staged
    /// it; no diff text is parsed, so no diff setting can hide a path.
    ///
    /// # Errors
    /// When git cannot read the index.
    pub fn changed_paths(&self) -> anyhow::Result<Vec<String>> {
        let listed = self.git_untrimmed(&[
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--no-renames",
            "--ignore-submodules=none",
            &self.base_commit,
        ])?;
        Ok(listed
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_string)
            .collect())
    }

    /// Where each of `lines` stands in `tree`, a tree this worktree's
    /// [`snapshot`](Self::snapshot) named: `(path, line number, the line)`
    /// for each line that holds one of them as written. Nothing when none
    /// does, or when git cannot search.
    pub fn find_lines(&self, tree: &str, lines: &[String]) -> Vec<(String, usize, String)> {
        if lines.is_empty() {
            return Vec::new();
        }
        let mut args = vec!["grep", "-z", "-n", "-F", "-I", "--no-color"];
        for line in lines {
            args.extend(["-e", line.as_str()]);
        }
        args.push(tree);
        // A search that matches nothing exits 1, which `git` reports as an
        // error: either way there is nothing found.
        self.git(&args)
            .map(|out| grep_found(tree, &out))
            .unwrap_or_default()
    }

    /// The flock's changes as a unified diff, for the overseer to review.
    /// Empty string if nothing changed or git errs.
    pub fn diff(&self) -> String {
        self.snapshot().map(|(_, diff)| diff).unwrap_or_default()
    }

    /// #880: run the repo-convention formatter (or the `NEWT_FLOCK_NORMALIZE`
    /// override) in the worktree before committing, so a model quirk (e.g. a
    /// dropped trailing newline) doesn't bounce off the gate's `fmt --check`.
    /// Best-effort: a missing/failing formatter warns and the commit still lands.
    fn normalize(&self) {
        // A polyglot repo can match several tooling packs → run every formatter.
        // Each is repo-configured, so it runs CONFINED (P4, see `run_confined_build`).
        for cmd in flock_normalize_commands(&self.worktree) {
            match run_confined_build(&self.worktree, &self.base, &cmd) {
                Ok((true, ..)) => {}
                Ok((false, ..)) => eprintln!(
                    "  flock normalize (`{cmd}`) failed — committing unformatted; the gate may flag it"
                ),
                Err(e) => eprintln!(
                    "  flock normalize (`{cmd}`) could not run ({e}) — committing unformatted"
                ),
            }
        }
    }

    /// **Land** the flock's work as a commit on a new `branch` in the SHARED object
    /// store, so verified work persists (a reviewable, mergeable branch the base
    /// repo sees) instead of being thrown away with the worktree. The worktree is a
    /// linked `git worktree`, so the commit + branch ref live in the common `.git`
    /// and survive `cleanup()`. Returns `(branch, short_sha)`; errs if nothing
    /// changed. (Provenance: a content-addressed commit, authored by the agent
    /// identity — the seam where agent-mesh signing later attests the flock member.)
    pub fn commit_to_branch(
        &self,
        branch: &str,
        author_name: &str,
        author_email: &str,
        message: &str,
    ) -> anyhow::Result<(String, String)> {
        // #880: normalize (format) the model's edits before staging, so a quirk
        // like a dropped trailing newline doesn't bounce off the gate.
        self.normalize();
        let (tree, _) = self.snapshot()?;
        self.commit_tree(&tree, branch, author_name, author_email, message)
    }

    /// Land `tree`, a [`snapshot`](Self::snapshot) of this worktree, as a
    /// commit on a new `branch`. The commit is made from the tree's id and
    /// not from the directory: the index is set to `tree` first, and the
    /// commit is refused unless it holds exactly that tree. Returns
    /// `(branch, short_sha)`; errs if the tree is the base's own.
    pub fn commit_tree(
        &self,
        tree: &str,
        branch: &str,
        author_name: &str,
        author_email: &str,
        message: &str,
    ) -> anyhow::Result<(String, String)> {
        // The commit's parent is the commit the tree was judged against.
        let head = self.git(&["rev-parse", "HEAD"])?;
        anyhow::ensure!(
            head == self.base_commit,
            "the worktree's HEAD moved from {} to {head} since it was created",
            self.base_commit
        );
        self.git(&["checkout", "-q", "-b", branch])?;
        self.git(&["read-tree", tree])?;
        // `diff --cached --quiet` exits 0 when the index matches HEAD (nothing to
        // land) → don't manufacture an empty commit.
        if self
            .git(&[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=none",
                "--cached",
                "--quiet",
            ])
            .is_ok()
        {
            anyhow::bail!("no changes to land");
        }
        self.git(&[
            "-c",
            &format!("user.name={author_name}"),
            "-c",
            &format!("user.email={author_email}"),
            "commit",
            "-q",
            "-m",
            message,
        ])?;
        let landed = self.git(&["rev-parse", "HEAD^{tree}"])?;
        anyhow::ensure!(
            landed == tree,
            "the commit holds tree {landed}, not the tree that was asked for ({tree})"
        );
        let sha = self.git(&["rev-parse", "--short", "HEAD"])?;
        Ok((branch.to_string(), sha))
    }

    /// Merge already-landed leaf branches into one review branch. The merge is
    /// performed in another detached worktree, so the operator's checkout is
    /// never switched or edited.
    pub fn consolidate_branches(
        base: &Path,
        id: &str,
        base_ref: &str,
        branches: &[String],
        author_name: &str,
        author_email: &str,
    ) -> anyhow::Result<(String, String)> {
        if branches.is_empty() {
            anyhow::bail!("no leaf branches to consolidate");
        }
        let ws = Self::create(base, id, base_ref, "true".to_string())?;
        let branch = format!("flock/{id}");
        ws.git(&["checkout", "-q", "-b", &branch])?;
        for leaf in branches {
            ws.git(&[
                "-c",
                &format!("user.name={author_name}"),
                "-c",
                &format!("user.email={author_email}"),
                "merge",
                "--no-edit",
                leaf,
            ])?;
        }
        let sha = ws.git(&["rev-parse", "--short", "HEAD"])?;
        Ok((branch, sha))
    }

    /// Retain the checkout while releasing its held descriptors.
    pub(crate) fn keep(mut self) {
        self.cleanup_on_drop = false;
    }

    /// Remove the worktree (best-effort). Called by `Drop`; also callable early.
    pub fn cleanup(&self) {
        let _ = git(
            &self.base,
            &[
                "worktree",
                "remove",
                "--force",
                self.worktree.to_str().unwrap_or_default(),
            ],
        );
    }
}

impl Drop for WorktreeWorkspace {
    fn drop(&mut self) {
        if self.cleanup_on_drop {
            self.cleanup();
        }
    }
}

impl Workspace for WorktreeWorkspace {
    fn files(&self) -> Vec<String> {
        // Tracked files in the worktree (gitignore-respecting, no junk).
        self.git(&["ls-files"])
            .map(|o| {
                o.lines()
                    .map(str::to_string)
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn read(&self, scope: &Scope<String>, path: &str) -> Option<String> {
        self.files.read(scope, path)
    }

    fn apply(&mut self, scope: &Scope<String>, edits: &[Edit]) -> Vec<String> {
        self.files.apply(scope, edits)
    }

    fn run_test(&self) -> (bool, String) {
        // The verify command (`just check` / `cargo test` / operator `--verify`)
        // runs the repo's own code in a worktree that may hold hostile content, so
        // it runs CONFINED (P4, see `run_confined_build`): env-empty, fs fenced to
        // the worktree + flock build dirs, network denied, fail-closed off the
        // kernel fence. `CARGO_TARGET_DIR` is a per-RUN shared target under the
        // flock root so the sequential leaves build incrementally (#697).
        match run_confined_build(&self.worktree, &self.base, &self.test_cmd) {
            Ok((ok, _, out)) => (ok, out),
            Err(e) => (false, format!("failed to run `{}`: {e}", self.test_cmd)),
        }
    }

    fn set_test_command(&mut self, cmd: &str) {
        self.test_cmd = cmd.to_string();
    }
}

/// The per-run shared cargo target for flock leaf verifies (#697): one dir under
/// the flock root that every (sequential, ephemeral) leaf reuses, so verifies build
/// incrementally instead of each cold. `base` is absolute (the `--dir`/cwd root),
/// so the path stays absolute and a leaf's own cwd never relativizes it.
fn flock_shared_target_dir(base: &Path) -> PathBuf {
    newt_core::scratch::scratch_root(base).join("flock-target")
}

/// GitHub issue/PR references in `goal`: `(owner, repo, kind, number)` for each
/// `github.com/<owner>/<repo>/(issues|pull)/<n>` URL. Tolerant of trailing
/// punctuation on the number and of the URL sitting in surrounding prose.
pub(crate) fn github_refs(goal: &str) -> Vec<(String, String, String, String)> {
    let mut refs = Vec::new();
    for token in goal.split(|c: char| c.is_whitespace() || "([]<>`".contains(c)) {
        let Some(path) = token
            .strip_prefix("https://github.com/")
            .or_else(|| token.strip_prefix("http://github.com/"))
            .or_else(|| token.strip_prefix("github.com/"))
        else {
            continue;
        };
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() < 4 {
            continue;
        }
        let num: String = parts[3]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if !num.is_empty() && (parts[2] == "issues" || parts[2] == "pull") {
            refs.push((
                parts[0].to_string(),
                parts[1].to_string(),
                parts[2].to_string(),
                num,
            ));
        }
    }
    refs
}

/// A unique worktree id for this run (pid + nanos — no extra deps).
pub(crate) fn worktree_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("flock-{}-{nanos}", std::process::id())
}

#[cfg(test)]
pub(crate) mod tests;

// Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:54 EST | Date: 2026-12-23
