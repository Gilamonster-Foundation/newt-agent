//! The shared dispatch guard for session worktree adoption (#2733).
use super::*;
use crate::worktree_adoption::{task_path_literal, AdoptedWorktree, Creation};
use crate::Caveats;
use std::path::{Path, PathBuf};

use super::git_words::{invocation, is_git as resembles_git, literal};
pub(super) mod administration;
pub(super) mod branch;
mod detect;
#[path = "worktree_git.rs"]
mod git_identity;
#[cfg(feature = "confine")]
pub(super) use git_identity::read_only as read_only_git;
mod nudge;
pub(super) mod prepare;

/// Match the actual Git subcommand, never words appearing in path operands.
fn worktree_add_args(words: &[String]) -> Option<&[String]> {
    let (verb, args, _) = invocation(words).ok()?;
    let (action, args) = args.split_first()?;
    (verb == "worktree" && action == "add").then_some(args)
}

/// #2753: advice only, never authority. Inspect the dispatched standalone Git
/// shape and its stderr separately from stdout, before output is combined/spilled.
/// Unrecognized option shapes deliberately receive no error-specific advice.
pub(super) fn creation_failure_hint(
    source: &str,
    envelope: &serde_json::Value,
    cwd: &str,
    read: &crate::Scope<String>,
) -> Option<&'static str> {
    if shell::envelope_outcome(envelope) != crate::ExecOutcome::Failed {
        return None;
    }
    let words = standalone_git_words(source)?;
    // #3754. Do not treat a process exit status as proof of a missing
    // capability. A stash may already have taken effect before failing.
    if words == ["git", "stash"]
        && ["stdout", "stderr"].iter().all(|key| {
            envelope
                .get(key)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|v| v.trim().is_empty())
        })
    {
        return Some("\nGit gave no diagnostic. Check `git status` and `git stash list` before retrying. Ask the operator to inspect the checkout if the state is unclear.");
    }
    // Admission allows only -C before the subcommand, not config overrides.
    let mut global = words.iter().skip(1);
    let mut word = global.next()?;
    let mut cwd = PathBuf::from(cwd);
    while word == "-C" {
        cwd = cwd.join(global.next()?);
        word = global.next()?;
    }
    if word != "worktree" {
        return None;
    }
    // Reuse the admission parser's Git/subcommand interpretation. Limit the
    // hint to explicit branch operands, avoiding guesses about HEAD or -d.
    let args = worktree_add_args(&words)?;
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let branch = match args.as_slice() {
        [path, branch] if !path.starts_with('-') => *branch,
        ["-b" | "-B", branch, _] | ["-b" | "-B", branch, _, _] => *branch,
        _ => return None,
    };
    let stderr = envelope.get("stderr")?.as_str()?;
    // #2778: without -b the final operand must already name a ref. Do not
    // suggest creating it when -b was present and the missing ref is a start point.
    let invalid_reference = format!("fatal: invalid reference: {branch}");
    if args.len() == 2 && stderr.lines().any(|line| line == invalid_reference) {
        return Some("\nWorktree hint: To create a new branch for the worktree, use `git worktree add -b <name> <path>`.");
    }
    let already_exists = format!("fatal: a branch named '{branch}' already exists");
    if args.first() == Some(&"-b") && stderr.lines().any(|line| line == already_exists) {
        let start = args.get(3).copied().unwrap_or("HEAD");
        if revision_oid(&cwd, &format!("refs/heads/{branch}"), read)
            .is_some_and(|oid| revision_oid(&cwd, start, read).as_ref() == Some(&oid))
        {
            return Some("\nWorktree hint: the existing branch equals the start point and has no commits of its own relative to it. Use `git worktree add <path> <branch>` without `-b` to attach it. If it is checked out in the original checkout, switch the original back with `git switch -` first.");
        }
        return Some("\nWorktree hint: the branch already exists; equality with the start point was not established. Preserve it and choose a new branch name for `git worktree add -b <new-branch> <path> [<start>]`. Do not create the branch in the original checkout first; -b creates it for the new worktree.");
    }
    let prefix = format!("fatal: '{branch}' is already used by worktree at ");
    stderr.lines().any(|line| line.starts_with(&prefix)).then_some(
        "\nWorktree hint: if you switched the original to that branch, switch it back with `git switch -`. To create a new task branch, pick a new branch name and run `git worktree add -b <new-branch> <path> [<start>]` as a standalone command. Do not create the branch in the original checkout first; -b creates it for the new worktree."
    )
}

/// Advisory ref reads reuse the broker's scoped, symlink-safe metadata readers.
/// Unsupported revision expressions remain unknown; no Git subprocess is run.
fn revision_oid(cwd: &Path, revision: &str, read: &crate::Scope<String>) -> Option<String> {
    #[cfg(test)]
    if let Ok(oid) = invalid_reference_tests::REFS
        .try_with(|refs| refs.get(&(cwd.to_owned(), revision.to_owned())).cloned())
    {
        return oid;
    }
    use crate::git_staging::{
        discover_git_dirs, is_hex_oid, read_branch_oid, read_head_branch, HeldRoots,
    };
    let held = HeldRoots::bind(read).ok()?;
    let (common, admin) = discover_git_dirs(cwd, &held).ok()?;
    if revision == "HEAD" {
        let head = held.read_to_string(&admin, Path::new("HEAD")).ok()??;
        if is_hex_oid(head.trim()) {
            return Some(head.trim().to_owned());
        }
        return read_branch_oid(&common, &read_head_branch(&admin, &held).ok()?, &held).ok();
    }
    if is_hex_oid(revision) {
        return Some(revision.to_owned());
    }
    read_branch_oid(
        &common,
        revision.strip_prefix("refs/heads/").unwrap_or(revision),
        &held,
    )
    .ok()
}

/// Cwd discovery may rule out the workspace's branch, never authorize a
/// different one. Linked checkouts share objects but have distinct HEADs.
pub(super) fn same_checkout(workspace: &str, cwd: &str, read: &crate::Scope<String>) -> bool {
    use crate::git_staging::{discover_git_dirs, HeldRoots};
    if workspace == cwd {
        return true;
    }
    let Ok(held) = HeldRoots::bind(read) else {
        return false;
    };
    let dirs = |path: &str| discover_git_dirs(Path::new(path), &held);
    dirs(workspace).is_ok_and(|own| dirs(cwd).is_ok_and(|actual| own == actual))
}

/// #3754. A detached task has no branch-derived metadata grant. Ask
/// before running Git, while the normal workspace and command limits apply.
/// A compound command, a different gitdir and a raw commit get no request.
pub(super) fn metadata_requests(
    mut declared: Vec<PermissionRequest>,
    source: &str,
    workspace: &str,
    brokered: bool,
    authority: &Caveats,
) -> Vec<PermissionRequest> {
    if !newt_policy::caveats::permits_path(&authority.fs_write, workspace) {
        return declared;
    }
    let Some(words) = standalone_git_words(source) else {
        return declared;
    };
    let commit = match words.as_slice() {
        [git, verb, ..] if git == "git" && verb == "commit" && brokered => true,
        [git, verb, flag, ..]
            if git == "git"
                && verb == "restore"
                && matches!(flag.as_str(), "--worktree" | "-W") =>
        {
            false
        }
        _ => return declared,
    };
    let reason = if commit {
        "Record the reviewed commit in this worktree's Git metadata and object store"
    } else {
        "Lock the worktree index while Git restores the requested files"
    };
    for target in crate::git_hardening::linked_git_write_targets(Path::new(workspace), commit) {
        let kind = DenialKind::FsWrite;
        if newt_policy::caveats::permits_path(&authority.fs_write, &target) {
            continue;
        }
        declared.retain(|r| r.kind != kind || r.target != target);
        declared.push(PermissionRequest {
            tool: "run_command".into(),
            kind,
            target,
            reason: format!("{reason} for {source:?}"),
            harness_bound: true,
        });
    }
    declared
}

/// Literal standalone Git argv, shared by advisory notices and task recording.
fn standalone_git_words(source: &str) -> Option<Vec<String>> {
    let inspection = crate::shell_inspect::inspect_shell(source).ok()?;
    let [command] = inspection.commands.as_slice() else {
        return None;
    };
    if !inspection.constructs.is_empty()
        || !inspection.warnings.is_empty()
        || !command.descendant_execs.is_empty()
        || !command.redirects.is_empty()
        || source.trim() != command.source.trim()
        || !command.program.as_deref().is_some_and(resembles_git)
    {
        return None;
    }
    let mut remaining = command.source.as_str();
    for word in &command.argv {
        remaining = remaining.trim_start().strip_prefix(word)?;
    }
    if !remaining.trim().is_empty() {
        return None;
    }
    let words = command
        .argv
        .iter()
        .map(|word| literal(word))
        .collect::<Option<Vec<_>>>()?;
    if words.iter().any(|word| word.contains(['\n', '\r'])) {
        return None;
    }
    Some(words)
}

/// A conservative refusal trigger, NEVER evidence authorizing adoption. Scan
/// every command independently of cwd/operand resolution and inspect children.
fn possible_creation(source: &str) -> bool {
    fn words(program: Option<&str>, argv: &[String]) -> bool {
        program.is_some_and(resembles_git)
            && argv.windows(2).any(|pair| {
                literal(&pair[0]).as_deref() == Some("worktree")
                    && literal(&pair[1]).as_deref() == Some("add")
            })
    }
    fn contains(inspection: &crate::shell_inspect::ShellInspection) -> bool {
        inspection.commands.iter().any(|command| {
            words(command.program.as_deref(), &command.argv)
                || command
                    .descendant_execs
                    .iter()
                    .any(|child| words(Some(&child.program), &child.argv))
        }) || inspection
            .constructs
            .iter()
            .any(|construct| construct.inspection.as_deref().is_some_and(contains))
    }
    match crate::shell_inspect::inspect_shell(source) {
        Ok(inspection) => contains(&inspection),
        Err(_) => {
            // An opaque sibling or malformed syntax can prevent ANY inventory.
            // Text can only force refusal here; it can never mint a candidate.
            static MARKER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(r"(?is)\bgit(?:\.exe)?\b.*\bworktree\b.*\badd\b")
                    .expect("fixed creation marker")
            });
            let text: String = source
                .replace("\\\n", "")
                .chars()
                .filter(|c| !matches!(c, '\'' | '"' | '\\'))
                .collect();
            MARKER.is_match(&text)
        }
    }
}

/// Why a possible worktree creation was not admitted. One text for every cause
/// told the model to rerun the command it had just run (#3254, #3690).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unverified {
    /// Siblings or syntax the verifier cannot project: the standalone form fixes it.
    Batch,
    Git,
    OtherRepository,
    Destination,
}

impl Unverified {
    fn refusal(self, bypass: bool) -> String {
        const HEAD: &str = "capability denied: cannot verify this worktree creation";
        let protection = if bypass {
            "; OCAP is disabled, so automatic worktree protection will not be armed"
        } else {
            " so it can become read-only before other mutations run"
        };
        match self {
            Self::Batch => format!("{HEAD} and its surrounding commands; run `git worktree add -b <new-branch> <path> [<start>]` as a standalone literal command in the original checkout{protection}. Do not create the branch in the original checkout first; -b creates it for the new worktree"),
            Self::Git => format!("{HEAD}: Git could not be authenticated for this session. Another form of the command will not help; ask the operator to run `newt doctor`"),
            Self::OtherRepository => format!("{HEAD}: it targets a repository other than this session's own, and a session can make a task worktree only of the repository it was started in. Another path or flag will not help; ask the operator to start newt inside that repository"),
            Self::Destination => format!("{HEAD}: the destination already holds a checkout, or it or this repository's Git metadata cannot be read with this session's permissions. Choose a destination beside the original checkout that does not exist yet"),
        }
    }
}

/// Keep absence distinct from an unresolved attempt. Once creation appears,
/// neither an ambiguous sibling nor failed candidate resolution may fall open.
fn creation_admission(
    bypass: bool,
    name: &str,
    args: &serde_json::Value,
    workspace: &str,
    caveats: &Caveats,
    engine: crate::ShellEngine,
    trusted_git: impl FnOnce(&Caveats) -> Result<PathBuf, ()>,
) -> Result<Option<(Creation, String)>, Unverified> {
    // Creation verification exists to arm confinement, which ambient execution
    // deliberately disables. Do not probe metadata or pin Git in that mode.
    if bypass
        || name != "run_command"
        || !args
            .get("command")
            .and_then(|v| v.as_str())
            .is_some_and(possible_creation)
    {
        return Ok(None);
    }
    if !creation_batch_is_read_only_after_add(args, engine, None) {
        return Err(Unverified::Batch);
    }
    let git = trusted_git(caveats).map_err(|()| Unverified::Git)?;
    if !creation_batch_is_read_only_after_add(args, engine, Some(&git)) {
        return Err(Unverified::Batch);
    }
    let candidate = creation(name, args, workspace, caveats, &git)?;
    let source = args["command"]
        .as_str()
        .and_then(|command| git_identity::pin(command, &git, caveats).ok())
        .ok_or(Unverified::Batch)?;
    Ok(Some((candidate, source)))
}

fn creation(
    name: &str,
    args: &serde_json::Value,
    workspace: &str,
    caveats: &Caveats,
    git: &Path,
) -> Result<Creation, Unverified> {
    use Unverified::{Batch, Destination, OtherRepository};
    if name != "run_command" {
        return Err(Batch);
    }
    let command = args.get("command").and_then(|v| v.as_str());
    let (cd, cmd) = split_leading_cd(command.ok_or(Batch)?);
    let cwd = resolve_exec_cwd(workspace, args.get("cwd").and_then(|v| v.as_str()));
    let cwd = resolve_exec_cwd(&cwd, cd.as_deref());
    let inspection = crate::shell_inspect::inspect_shell(&cmd).map_err(|_| Batch)?;
    for command in inspection.commands {
        if command.program.as_deref() == Some("cd") {
            return Err(Batch);
        }
        if !git_identity::matches(command.program.as_deref().ok_or(Batch)?, git) {
            continue;
        }
        let words = command
            .argv
            .iter()
            .map(|s| git_identity::argument(s))
            .collect::<Option<Vec<_>>>()
            .ok_or(Batch)?;
        let Some(add_args) = worktree_add_args(&words) else {
            continue;
        };
        let mut args = words.iter().skip(1);
        let mut git_cwd = PathBuf::from(&cwd);
        let mut word = args.next().ok_or(Batch)?;
        while word == "-C" {
            git_cwd = git_cwd.join(args.next().ok_or(Batch)?);
            word = args.next().ok_or(Batch)?;
        }
        if word != "worktree" {
            return Err(Batch); // Only the supported -C selector may change Git's cwd.
        }
        let mut args = add_args.iter();
        let mut destination = None;
        while let Some(word) = args.next() {
            match word.as_str() {
                "-b" | "-B" | "--reason" => {
                    args.next().ok_or(Batch)?;
                }
                "--" => {
                    destination = args.next();
                    break;
                }
                "-f" | "--force" | "-d" | "--detach" | "--checkout" | "--no-checkout"
                | "--lock" | "-q" | "--quiet" => {}
                flag if flag.starts_with('-') => return Err(Batch),
                _ => {
                    destination = Some(word);
                    break;
                }
            }
        }
        // The actual creation repository must also be this session's original.
        let destination = git_cwd.join(destination.ok_or(Batch)?);
        let candidate = Creation::before(Path::new(workspace), &destination, caveats);
        return match candidate {
            // Once found, the whole batch must pass the mutation check below.
            // A later cd/dynamic command must not erase this execution boundary.
            Some(candidate) if candidate.matches_source(&git_cwd) => Ok(candidate),
            // A session started outside any repository has no original to match.
            None if crate::worktree_adoption::common_git_dir(Path::new(workspace)).is_some() => {
                Err(Destination)
            }
            _ => Err(OtherRepository),
        };
    }
    Err(Batch)
}

// SafeSubset spawns these names externally; only actual shell builtins qualify.
fn display_builtin(program: &str, engine: crate::ShellEngine) -> bool {
    matches!(program, "echo" | "printf" | "pwd") && engine != crate::ShellEngine::SafeSubset
}

// Adoption is an execution boundary: a compound creation must not write the
// original checkout later in the SAME shell before the outer guard can run.
fn creation_batch_is_read_only_after_add(
    args: &serde_json::Value,
    engine: crate::ShellEngine,
    git: Option<&Path>,
) -> bool {
    let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
        return false;
    };
    let (_, command) = split_leading_cd(command);
    let Ok(inspection) = crate::shell_inspect::inspect_shell(&command) else {
        return false;
    };
    if !inspection.constructs.is_empty() {
        return false; // Nested evaluation is not an exact read-only sibling.
    }
    let mut additions = 0;
    let safe = inspection.commands.iter().all(|c| {
        if !c.descendant_execs.is_empty()
            || !c
                .argv
                .first()
                .is_some_and(|word| c.source.starts_with(word))
        {
            return false;
        }
        let Some(words) = c
            .argv
            .iter()
            .map(|s| git_identity::argument(s))
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        let args: Vec<_> = words.iter().skip(1).map(String::as_str).collect();
        match c.program.as_deref() {
            // Preflight rejects unsafe syntax before resolving any executable;
            // admission then repeats this check against the pinned identity.
            Some(program)
                if git.map_or_else(
                    || resembles_git(program),
                    |git| git_identity::matches(program, git),
                ) =>
            {
                if worktree_add_args(&words).is_some() {
                    additions += 1;
                    c.redirects.iter().all(|r| {
                        r.fd == Some(2)
                            && r.operation
                                == crate::shell_inspect::RedirectOperation::DuplicateOutput
                            && r.target == "1"
                    })
                } else {
                    c.redirects.is_empty() && git_identity::read_only(&args)
                }
            }
            // #2810: a stdin-only tail or head is read-only, but its basename
            // is not identity. pin() authenticates and pins its executable
            // before the batch may run with creation authority.
            Some("tail" | "head") => {
                // #2810: stdin must remain the pipeline, not a file or a
                // replacement descriptor. Git's 2>&1 is on the Git stage.
                c.redirects.is_empty()
                    && (words.len() == 1
                        || super::super::routing::parse_trim_spec(&words.join(" ")).is_some())
            }
            // Only actual shell builtins have an intrinsic implementation.
            Some(program) => c.redirects.is_empty() && display_builtin(program, engine),
            None => false,
        }
    });
    safe && additions == 1
}

struct Guard<'p, 'g> {
    policy: &'p AdoptedWorktree,
    inner: Option<&'g mut dyn PermissionGate>,
}
impl Guard<'_, '_> {
    fn decision(&self, decision: PermissionDecision) -> PermissionDecision {
        match decision {
            PermissionDecision::Allow(c) => PermissionDecision::Allow(self.policy.attenuate(&c)),
            PermissionDecision::Deny => PermissionDecision::Deny,
        }
    }
    fn blocked(&self, requests: &[PermissionRequest]) -> bool {
        requests.iter().any(|r| {
            matches!(r.kind, DenialKind::FsWrite | DenialKind::Build)
                && self.policy.blocked(Path::new(&r.target))
        })
    }
}
impl PermissionGate for Guard<'_, '_> {
    fn session_clock(&self) -> Option<newt_policy::generation::SessionClock> {
        self.inner.as_deref().and_then(|gate| gate.session_clock())
    }

    fn refresh_caveats(&mut self, baseline: &Caveats) -> PermissionDecision {
        let decision = self.inner.as_deref_mut().map_or_else(
            || PermissionDecision::Allow(baseline.clone()),
            |g| g.refresh_caveats(baseline),
        );
        self.decision(decision)
    }
    fn ask(&mut self, requests: &[PermissionRequest]) -> PermissionDecision {
        if self.blocked(requests) {
            return PermissionDecision::Deny;
        }
        let decision = self
            .inner
            .as_deref_mut()
            .map_or(PermissionDecision::Deny, |g| g.ask(requests));
        self.decision(decision)
    }
    fn ask_with_caveats(
        &mut self,
        base: &Caveats,
        requests: &[PermissionRequest],
    ) -> PermissionDecision {
        self.ask_with_command_review(base, requests, None)
    }

    fn ask_with_command_review(
        &mut self,
        base: &Caveats,
        requests: &[PermissionRequest],
        review: Option<newt_policy::permissions::ShellReview<'_>>,
    ) -> PermissionDecision {
        if self.blocked(requests) {
            return PermissionDecision::Deny;
        }
        let decision = self
            .inner
            .as_deref_mut()
            .map_or(PermissionDecision::Deny, |g| {
                g.ask_with_command_review(base, requests, review)
            });
        self.decision(decision)
    }
    fn ask_dependency_fetch(
        &mut self,
        prepared: &Caveats,
        request: &PermissionRequest,
    ) -> PermissionDecision {
        let decision = self
            .inner
            .as_deref_mut()
            .map_or(PermissionDecision::Deny, |g| {
                g.ask_dependency_fetch(prepared, request)
            });
        self.decision(decision)
    }
    fn requires_publication_review(&self) -> bool {
        self.inner
            .as_deref()
            .is_some_and(|g| g.requires_publication_review())
    }
    fn confirm_git_read_loop(&mut self, source: &str, cwd: &str) -> bool {
        self.inner
            .as_deref_mut()
            .is_some_and(|g| g.confirm_git_read_loop(source, cwd))
    }
    fn ask_question(&mut self, q: &str) -> newt_policy::permissions::HumanQuestionOutcome {
        self.inner.as_deref_mut().map_or(
            newt_policy::permissions::HumanQuestionOutcome::Unavailable,
            |g| g.ask_question(q),
        )
    }
    fn ask_choice(
        &mut self,
        question: &str,
        options: &[newt_policy::permissions::ChoiceSpec],
    ) -> newt_policy::permissions::HumanQuestionOutcome {
        self.inner.as_deref_mut().map_or(
            newt_policy::permissions::HumanQuestionOutcome::Unavailable,
            |gate| gate.ask_choice(question, options),
        )
    }
    fn consume_pending_once(&mut self, kind: DenialKind, target: &str) {
        if let Some(g) = self.inner.as_deref_mut() {
            g.consume_pending_once(kind, target);
        }
    }
    fn queue_pending_once(&mut self, kind: DenialKind, target: &str) {
        if let Some(g) = self.inner.as_deref_mut() {
            g.queue_pending_once(kind, target);
        }
    }
    fn queue_command_retry(&mut self, command: &str, cwd: &str, requests: &[PermissionRequest]) {
        if let Some(g) = self.inner.as_deref_mut() {
            g.queue_command_retry(command, cwd, requests);
        }
    }
    fn apply_command_retry(&mut self, command: &str, cwd: &str, base: &Caveats) -> Caveats {
        let c = self.inner.as_deref_mut().map_or_else(
            || base.clone(),
            |g| g.apply_command_retry(command, cwd, base),
        );
        self.policy.attenuate(&c)
    }
    fn apply_pending_once(&mut self, kind: DenialKind, target: &str, base: &Caveats) -> Caveats {
        let c = self.inner.as_deref_mut().map_or_else(
            || base.clone(),
            |g| g.apply_pending_once(kind, target, base),
        );
        self.policy.attenuate(&c)
    }
}

const UNARMED_NOTICE: &str = "Warning: worktree protection is not armed because OCAP is disabled; the original checkout remains writable under existing permissions. Use a confined session for automatic original-checkout protection.";

/// Verified creation can only arm a fence when the executor honors it. The
/// bypass is frozen launch policy; broad grants alone do not disable adoption.
fn record_verified_creation(
    session: &crate::worktree_adoption::WorktreeSession,
    adopted: AdoptedWorktree,
    bypass: bool,
) -> String {
    if let Some(branch) = &adopted.task_branch {
        session.record_task_worktree(&adopted.worktree, branch);
    }
    if bypass {
        format!(
            "Task worktree created: {}. {UNARMED_NOTICE}",
            task_path_literal(&adopted.worktree)
        )
    } else {
        let notice = format!(
            "Adopted task worktree: {}. The original checkout and shared config are now read-only for this task. Use git -c user.name=… -c user.email=… for per-command identity. Any uncommitted changes in the original checkout are now read-only; copy them into the new worktree and commit there, or ask the operator for /permissions worktree-lift.",
            task_path_literal(&adopted.worktree)
        );
        session.adopt(adopted);
        notice
    }
}

fn cleanup_creation(
    presentation: &mut dyn ToolPresentation,
    candidate: &Creation,
    mut result: String,
) -> String {
    if let Some(notice) = candidate.cleanup_notice() {
        presentation.preview(&notice, 0);
        result.push_str(&format!("\n{notice}"));
    }
    result
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute(
    presentation: &mut dyn ToolPresentation,
    name: &str,
    args: &serde_json::Value,
    workspace: &str,
    color: bool,
    tool_output_lines: usize,
    caveats: &Caveats,
    mcp: &mut dyn McpTools,
    collab: ToolCollaborators<'_, '_>,
    tool_offload: bool,
    disposition: PromptDisposition,
) -> String {
    let bypass = ocap_disabled();
    let session = collab.worktree_session;
    let policy = session.and_then(crate::worktree_adoption::WorktreeSession::snapshot);
    // Resolve redundant or unavailable creation from session state before
    // probing paths or permissions. No part of this command batch needs to run.
    if !bypass
        && name == "run_command"
        && (session.is_none() || policy.is_some())
        && args
            .get("command")
            .and_then(|v| v.as_str())
            .is_some_and(possible_creation)
    {
        if let Some(invocation) = collab.invocation {
            invocation.host();
        }
        if let Some(policy) = &policy {
            return format!(
                "Task worktree already bound: {}. Commands default there and stop if the binding is unavailable. No command was run.",
                task_path_literal(&policy.worktree)
            );
        }
        if let Some(slot) = collab.execution {
            let _ = slot.set(crate::ExecOutcome::Denied);
        }
        return "capability denied: no worktree session is available to bind a task worktree; no command was run".into();
    }
    // #2771: choose the file-tool base once, before both the adoption fence
    // and native dispatch. This changes path resolution, never authority.
    // Shell calls (including routed file reads) retain their explicit cwd.
    let task_root = match matches!(
        name,
        "read_file" | "write_file" | "edit_file" | "delete_file" | "list_dir" | "find" | "grep"
    )
    .then(|| crate::agentic::selected_target::root(workspace, session))
    .transpose()
    {
        Ok(root) => root,
        Err(error) => {
            if let Some(invocation) = collab.invocation {
                invocation.host();
            }
            if let Some(slot) = collab.execution {
                let _ = slot.set(crate::ExecOutcome::Unavailable);
            }
            return error;
        }
    };
    // Absolute searches retain the original workspace-only boundary. Only
    // relative operands select the task's search root; no fence is widened.
    let absolute_search = matches!(name, "find" | "grep")
        && args
            .get("path")
            .and_then(|p| p.as_str())
            .is_some_and(|p| Path::new(p).is_absolute());
    let workspace = task_root
        .as_deref()
        .filter(|_| !absolute_search)
        .and_then(Path::to_str)
        .unwrap_or(workspace);
    let objective = collab.prompt_context.map(|context| context.active_text());
    let command_directory = collab.command_directory;
    let mut collab = collab;
    // Project the approved workspace switch before refreshing current ceilings.
    // Native file tools must see the same limits as the shell; never re-project
    // after a gate has removed an axis or refused the current policy.
    let task_authority = if let Some(policy) = &policy {
        let projected = policy.attenuate(&policy.task_authority(caveats));
        let current = match collab.permission_gate.as_deref_mut() {
            Some(gate) => match gate.refresh_caveats(&projected) {
                PermissionDecision::Allow(current) => current,
                PermissionDecision::Deny => {
                    if let Some(invocation) = collab.invocation {
                        invocation.host();
                    }
                    if let Some(slot) = collab.execution {
                        let _ = slot.set(crate::ExecOutcome::Denied);
                    }
                    return "capability denied: current permissions refuse task worktree access"
                        .into();
                }
            },
            None => projected,
        };
        Some(policy.attenuate(&current))
    } else {
        None
    };
    let caveats = task_authority.as_ref().unwrap_or(caveats);
    let mut normalized = match shell::command_args_with_default_cwd(
        name,
        args,
        workspace,
        collab.default_command_cwd,
        collab.worktree_session,
    ) {
        Ok(args) => args,
        Err(error) => {
            if let Some(invocation) = collab.invocation {
                invocation.host();
            }
            if let Some(slot) = collab.execution {
                let _ = slot.set(crate::ExecOutcome::Unavailable);
            }
            return error;
        }
    };
    // #3298: a post-success reminder is too late to protect the original branch.
    if name == "run_command" {
        if let (Some(session), Some(objective), Some(raw)) = (
            session,
            objective,
            normalized.get("command").and_then(|value| value.as_str()),
        ) {
            let (cd, command) = shell::split_leading_cd(raw);
            let base = shell::resolve_exec_cwd(
                workspace,
                normalized.get("cwd").and_then(|value| value.as_str()),
            );
            let cwd = PathBuf::from(shell::resolve_exec_cwd(&base, cd.as_deref()));
            if let Some(hint) =
                nudge::branch_in_place(session, objective, &command, &cwd, &caveats.fs_read)
            {
                if let Some(invocation) = collab.invocation {
                    invocation.host();
                }
                if let Some(slot) = collab.execution {
                    let _ = slot.set(crate::ExecOutcome::Denied);
                }
                presentation.preview(hint, 0);
                return hint.into();
            }
        }
    }
    // Announce only an implicit task default, never an explicit cwd/dir/cd.
    // Keep the path chosen for this call; the inner dispatcher receives the
    // same projected args, rather than independently choosing another root.
    let command_default_notice = shell::command_cwd_key(name).and_then(|key| {
        if args.get(key).is_some()
            || args
                .get("command")
                .and_then(|v| v.as_str())
                .is_some_and(|cmd| shell::split_leading_cd(cmd).0.is_some())
        {
            return None;
        }
        let task = session?.task_root(Path::new(workspace)).ok()??;
        let child_path = dunce::simplified(&task);
        (normalized.get(key)?.as_str()? == child_path.to_str()?).then(|| {
            format!(
                "Commands now run in the task worktree {}",
                task_path_literal(child_path)
            )
        })
    });
    let admission = session.filter(|_| policy.is_none()).map_or(Ok(None), |_| {
        creation_admission(
            bypass,
            name,
            &normalized,
            workspace,
            caveats,
            shell::shell_engine(),
            git_identity::resolve,
        )
    });
    let candidate = match admission {
        Ok(candidate) => candidate,
        Err(cause) => {
            if let Some(invocation) = collab.invocation {
                invocation.host();
            }
            if let Some(slot) = collab.execution {
                let _ = slot.set(crate::ExecOutcome::Denied);
            }
            return cause.refusal(bypass);
        }
    };
    if candidate
        .as_ref()
        .is_some_and(|(candidate, _)| candidate.nested_in_original())
    {
        if let Some(invocation) = collab.invocation {
            invocation.host();
        }
        if let Some(slot) = collab.execution {
            let _ = slot.set(crate::ExecOutcome::Denied);
        }
        return "capability denied: the task worktree must be outside the original checkout; choose a sibling destination, for example `git worktree add -b <new-branch> ../<name> [<start>]`".into();
    }
    let mut candidate = candidate.map(|(candidate, source)| {
        normalized.to_mut()["command"] = source.into();
        candidate
    });
    let creation_authority = if let Some(candidate) = candidate.as_mut() {
        match prepare::creation(
            candidate,
            &normalized,
            workspace,
            caveats,
            &mut collab.permission_gate,
        ) {
            Ok(authority) => Some(authority),
            Err(reason) => {
                if let Some(invocation) = collab.invocation {
                    invocation.host();
                }
                if let Some(slot) = collab.execution {
                    let _ = slot.set(crate::ExecOutcome::Denied);
                }
                return cleanup_creation(
                    presentation,
                    candidate,
                    format!("capability denied: {reason}"),
                );
            }
        }
    } else {
        None
    };
    let caveats = creation_authority.as_ref().unwrap_or(caveats);
    let args = normalized.as_ref();
    let execution = collab.execution;
    let publication = collab.governed_pr;
    if let Some(candidate) = &candidate {
        if let Err(reason) = candidate.ready() {
            if let Some(invocation) = collab.invocation {
                invocation.host();
            }
            if let Some(slot) = execution {
                let _ = slot.set(crate::ExecOutcome::Denied);
            }
            return cleanup_creation(
                presentation,
                candidate,
                format!("capability denied: {reason}"),
            );
        }
    }
    let before = (name == "run_command" && session.is_some())
        .then(|| detect::Snapshot::before(Path::new(workspace), &caveats.fs_read))
        .flatten();
    // Observe under the same approved projection and refreshed ceilings as
    // dispatch. The backend loop's base scope may exclude the task checkout.
    let workspace_change = collab.workspace_change;
    let before_change = if workspace_change.is_some() {
        crate::agentic::progress_workspace_state(name, args, workspace, &caveats.fs_read, session)
            .await
    } else {
        None
    };
    // #2831: keep the large tool state off the provider/cancellation stack.
    let mut result = if let Some(policy) = &policy {
        let refuse_git = name == "git"
            && !matches!(
                args.get("op").and_then(|v| v.as_str()).unwrap_or(""),
                "status" | "log" | "diff" | "show" | "branch-list" | "blame" | "rev-parse"
            )
            && policy.blocked(
                &Path::new(workspace).join(args.get("cwd").and_then(|v| v.as_str()).unwrap_or(".")),
            );
        let refuse = matches!(name, "write_file" | "edit_file" | "delete_file")
            && args
                .get("path")
                .and_then(|v| v.as_str())
                .is_some_and(|p| policy.blocked(&Path::new(workspace).join(p)));
        // These modes deliberately bypass kernel enforcement. A task guard
        // must not silently become advisory under that explicit bypass.
        if refuse_git
            || !policy.valid(caveats)
            || refuse
            || (bypass && matches!(name, "run_command" | "lifecycle" | "build_exec"))
        {
            if let Some(invocation) = collab.invocation {
                invocation.host();
            }
            if let Some(slot) = execution {
                let _ = slot.set(crate::ExecOutcome::Denied);
            }
            return policy.notice();
        }
        let narrowed = policy.attenuate(caveats);
        let mut gate = Guard {
            policy,
            inner: collab.permission_gate.take(),
        };
        Box::pin(execute_tool_unadopted(
            presentation,
            name,
            args,
            workspace,
            color,
            tool_output_lines,
            &narrowed,
            mcp,
            ToolCollaborators {
                permission_gate: Some(&mut gate),
                ..collab
            },
            tool_offload,
            disposition,
            None,
        ))
        .await
    } else if let Some(candidate) = &candidate {
        let mut guard = prepare::Guard {
            candidate,
            inner: collab.permission_gate.take(),
        };
        Box::pin(execute_tool_unadopted(
            presentation,
            name,
            args,
            workspace,
            color,
            tool_output_lines,
            caveats,
            mcp,
            ToolCollaborators {
                permission_gate: Some(&mut guard),
                ..collab
            },
            tool_offload,
            disposition,
            Some(candidate),
        ))
        .await
    } else {
        Box::pin(execute_tool_unadopted(
            presentation,
            name,
            args,
            workspace,
            color,
            tool_output_lines,
            caveats,
            mcp,
            collab,
            tool_offload,
            disposition,
            None,
        ))
        .await
    };
    if let (Some(slot), Some(before)) = (workspace_change, before_change) {
        if let Some(after) = crate::agentic::progress_workspace_state(
            name,
            args,
            workspace,
            &caveats.fs_read,
            session,
        )
        .await
        {
            let _ = slot.set((before, after));
        }
    }
    if let (Some(session), Some(notice)) = (session, command_default_notice) {
        if !session
            .command_cwd_notice_shown
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            presentation.preview(&notice, 0);
            result.push_str(&format!("\n{notice}"));
        }
    }
    // This describes launch policy, not verified creation success. Recognition
    // is text-only so even unsupported platforms never enter the verifier.
    if bypass
        && session.is_some()
        && name == "run_command"
        && normalized
            .get("command")
            .and_then(|value| value.as_str())
            .is_some_and(possible_creation)
    {
        if let Some(session) = session {
            nudge::record_unarmed_creation(
                session,
                &normalized,
                workspace,
                execution.and_then(|slot| slot.get()),
            );
        }
        presentation.preview(UNARMED_NOTICE, 0);
        result.push_str(&format!("\n{UNARMED_NOTICE}"));
    }
    if let Some(candidate) = &candidate {
        result = cleanup_creation(presentation, candidate, result);
    }
    if let (Some(session), Some(candidate)) = (session, candidate) {
        if matches!(
            execution.and_then(|slot| slot.get()),
            Some(crate::ExecOutcome::Passed | crate::ExecOutcome::Failed)
        ) {
            if let Some(adopted) = candidate.verify() {
                // Reuse the existing bind-once identity cache for later native
                // Git dispatch; never replace an identity another call pinned.
                let _ = crate::git_hardening::ambient_gitdir_write_grant(&adopted.worktree);
                let notice = record_verified_creation(session, adopted, bypass);
                if bypass {
                    // Visible to the operator even when shell output has an
                    // independently folded/overridden result presentation.
                    presentation.preview(&notice, 0);
                }
                result.push_str(&format!("\n{notice}"));
            }
        }
    }
    if let (Some(session), Some(before)) = (session, before) {
        if let Some(notice) = before.record(
            session,
            Path::new(workspace),
            &normalized,
            execution.and_then(|slot| slot.get()),
        ) {
            presentation.preview(&notice, 0);
            result.push_str(&format!("\n{notice}"));
        }
    }
    if let Some(policy) = &policy {
        // Shell denials are classified from their structured filesystem evidence
        // at dispatch. An exec miss or pending grant is not an adoption fence.
        if name != "run_command"
            && execution.and_then(|slot| slot.get()) == Some(&crate::ExecOutcome::Denied)
        {
            result.push_str(&format!("\n{}", policy.notice()));
        } else if execution.and_then(|slot| slot.get()) == Some(&crate::ExecOutcome::Failed) {
            result.push_str(&format!(
                "\nTask worktree: {}. The original checkout remains read-only.",
                task_path_literal(&policy.worktree)
            ));
        }
    }
    if disposition == PromptDisposition::Act {
        if let (Some(session), Some(objective)) = (session, objective) {
            if let Some(hint) = crate::agentic::publish_early::after_tool(
                session,
                objective,
                name,
                args,
                workspace,
                execution.and_then(|slot| slot.get()).copied(),
                publication.and_then(|slot| slot.get()),
                &caveats.fs_read,
                command_directory
                    .and_then(|slot| slot.get())
                    .map(PathBuf::as_path),
            ) {
                result.push_str(&format!("\n{hint}"));
            }
        }
    }
    result
}

#[cfg(test)]
#[path = "../tools_tests/worktree_adoption.rs"]
mod tests;

#[cfg(test)]
#[path = "../tools_tests/worktree_adoption_round2.rs"]
mod round2_tests;

#[cfg(test)]
#[path = "../tools_tests/worktree_adoption_round3.rs"]
mod round3_tests;

#[cfg(test)]
#[path = "../tools_tests/worktree_adoption_round5.rs"]
mod round5_tests;

#[cfg(test)]
#[path = "../tools_tests/worktree_adoption_round6.rs"]
mod round6_tests;

#[cfg(test)]
#[path = "../tools_tests/worktree_adoption_fullaccess.rs"]
mod fullaccess_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "../tools_tests/worktree_adoption_refs.rs"]
mod refs_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "../tools_tests/worktree_adoption_nested.rs"]
mod nested_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "../tools_tests/worktree_adoption_sibling.rs"]
mod sibling_tests;

#[cfg(test)]
mod invalid_reference_tests {
    use super::*;

    tokio::task_local! {
        pub(super) static REFS: std::collections::HashMap<(PathBuf, String), String>;
    }

    #[test]
    fn worktree_3298_existing_branch_at_start_gets_attach_guidance() {
        let failure = serde_json::json!({"exit_code":128,"stderr":"fatal: a branch named 'task' already exists"});
        for (command, cwd, start) in [
            ("git worktree add -b task ../task main", "original", "main"),
            ("git worktree add -b task ../task", "original", "HEAD"),
            (
                "git -C child worktree add -b task ../task main",
                "original/child",
                "main",
            ),
        ] {
            for tip in [Some("a"), Some("b"), None] {
                let mut refs = std::collections::HashMap::from([(
                    (PathBuf::from(cwd), "refs/heads/task".into()),
                    "a".repeat(40),
                )]);
                if let Some(tip) = tip {
                    refs.insert((PathBuf::from(cwd), start.into()), tip.repeat(40));
                }
                REFS.sync_scope(refs, || {
                    let (text, outcome) = shell::confined_result(
                        command,
                        "original",
                        &failure,
                        &Caveats::top(),
                        false,
                        |_| String::new(),
                        Default::default(),
                    );
                    assert_eq!(outcome, crate::ExecOutcome::Failed);
                    assert!(text.contains("Worktree hint:"), "{text}");
                    for phrase in [
                        "no commits of its own",
                        "git worktree add <path> <branch>",
                        "without `-b`",
                    ] {
                        assert_eq!(text.contains(phrase), tip == Some("a"), "{text}");
                    }
                });
            }
        }
    }

    #[test]
    fn worktree_3298_existing_branch_hint_requires_matching_failed_stderr() {
        let command = "git worktree add -b task ../task main";
        let fatal = "fatal: a branch named 'task' already exists";
        for (source, envelope) in [
            (command, serde_json::json!({"exit_code":0,"stderr":fatal})),
            (command, serde_json::json!({"exit_code":128,"stdout":fatal})),
            (
                command,
                serde_json::json!({"exit_code":128,"stderr":fatal,"denied":true}),
            ),
            (
                command,
                serde_json::json!({"exit_code":128,"stderr":fatal,"timed_out":true}),
            ),
            (
                command,
                serde_json::json!({"exit_code":128,"stderr":"fatal: a branch named 'other' already exists"}),
            ),
            (
                "echo fake; git worktree add -b task ../task main",
                serde_json::json!({"exit_code":128,"stderr":fatal}),
            ),
            (
                "git worktree add -B task ../task main",
                serde_json::json!({"exit_code":128,"stderr":fatal}),
            ),
        ] {
            REFS.sync_scope(Default::default(), || {
                assert!(creation_failure_hint(
                    source,
                    &envelope,
                    "original",
                    &crate::Scope::none()
                )
                .is_none());
            });
        }
    }

    #[test]
    fn worktree_3298_already_used_guidance_teaches_branch_at_creation() {
        let hint = creation_failure_hint(
            "git worktree add ../task main",
            &serde_json::json!({"exit_code":128,"stderr":"fatal: 'main' is already used by worktree at 'original'"}),
                "original", &crate::Scope::none(),
        ).expect("worktree guidance");
        assert!(
            hint.contains("Do not create the branch in the original checkout first"),
            "{hint}"
        );
    }

    /// #2778: only the missing explicit branch of worktree add gets -b advice.
    #[test]
    fn worktree_invalid_reference_2778_requires_matching_git_failure() {
        let hint = "\nWorktree hint: To create a new branch for the worktree, use `git worktree add -b <name> <path>`.";
        let failed = |stderr: &str| serde_json::json!({"exit_code":128,"stderr":stderr});
        for command in [
            "git worktree add ../task task",
            "git -C repo worktree add '../task path' task",
        ] {
            assert_eq!(
                creation_failure_hint(
                    command,
                    &failed("fatal: invalid reference: task\r\n"),
                    "original",
                    &crate::Scope::none()
                ),
                Some(hint)
            );
        }
        for (command, envelope) in [
            (
                "git worktree add ../task task",
                failed("prefix fatal: invalid reference: task"),
            ),
            (
                "git worktree add ../task task",
                failed("fatal: invalid reference: task-extra"),
            ),
            (
                "git worktree add ../task task",
                failed("fatal: invalid reference: other"),
            ),
            (
                "git checkout task",
                failed("fatal: invalid reference: task"),
            ),
            (
                "echo 'git worktree add ../task task'",
                failed("fatal: invalid reference: task"),
            ),
            (
                "git worktree add -b task ../task missing",
                failed("fatal: invalid reference: missing"),
            ),
            (
                "git worktree add ../task task",
                serde_json::json!({"exit_code":0,"stderr":"fatal: invalid reference: task"}),
            ),
            (
                "git worktree add ../task task",
                serde_json::json!({"exit_code":128,"stdout":"fatal: invalid reference: task","stderr":""}),
            ),
            (
                "git worktree add ../task task",
                serde_json::json!({"exit_code":128,"stderr":"fatal: invalid reference: task","denied":true}),
            ),
            (
                "echo fake; git worktree add ../task task",
                failed("fatal: invalid reference: task"),
            ),
        ] {
            assert!(
                creation_failure_hint(command, &envelope, "original", &crate::Scope::none())
                    .is_none(),
                "{command}: {envelope}"
            );
        }
    }
}

#[cfg(test)]
#[path = "../tools_tests/worktree_command_cwd.rs"]
mod command_cwd_tests;

#[cfg(test)]
#[path = "../tools_tests/worktree_detect.rs"]
mod detect_tests;

/// #3754. Explain an empty, unsuccessful stash result without attributing
/// it to a permission denial. A real diagnostic still stands on its own.
#[test]
fn an_empty_failed_stash_result_offers_a_diagnostic() {
    let hint = |command: &str, code: i32, err: &str| {
        creation_failure_hint(
            command,
            &serde_json::json!({"exit_code":code,"stderr":err,"stdout":""}),
            ".",
            &crate::Scope::none(),
        )
    };
    let line = hint("git stash", 1, "").unwrap();
    assert!(line.contains("git status") && !line.contains("denied"));
    assert!(hint("git stash", 0, "").is_none());
    assert!(hint("git stash", 1, "note").is_none());
    assert!(hint("git stash && git status", 1, "").is_none());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 18:13 EST | Date: 2026-12-26
