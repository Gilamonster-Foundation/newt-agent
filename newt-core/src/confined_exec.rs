//! `ConstrainedExecutor` — the single confined-subprocess seam (P4 /
//! `p4-constrained-executor`).
//!
//! # Why this exists
//!
//! Attacker-influenced subprocesses — a model-authored `run_command`, a
//! repository-configured `build_check_cmd`, a roadmap `verify` string, a flock
//! formatter — historically each reached the OS through a *raw* `sh -c` /
//! `Command::spawn` that inherited newt's full environment and ran with no
//! kernel confinement. That is one whole class of confused-deputy escapes, one
//! per spawn site. This module makes the escape *unrepresentable* by giving
//! every such spawn ONE typed door.
//!
//! An [`ExecRequest`] declares, explicitly and up front, everything the child
//! is allowed: its `program` + `args`, its `cwd`, the [`Caveats`] fence
//! (fs / net / exec authority), the exact environment grants (nothing else — the
//! child starts env-EMPTY), and its [`ExecOrigin`] trust class. The executor
//! then mints the confinement through the SAME audited path
//! [`newt-mcp-client`](../../newt_mcp_client) already uses for MCP stdio servers
//! —  `agent_bridle::ConfinedCommand` + the `Gate` — so a single, reviewed
//! implementation confines them all.
//!
//! # The fail-closed law (targets #7–#10)
//!
//! An [`ExecOrigin::AgentInfluenced`] request is minted under a **`Kernel`
//! strength floor**. `agent_bridle::ConfinedCommand::spawn` then refuses
//! (`confinement_unenforceable`) whenever a restricted fs axis cannot be
//! *kernel*-enforced — on Linux without Landlock, or on any platform without a
//! kernel fs backend at all. So:
//!
//! - **#7** no attacker-influenced child runs outside this executor (raw spawns
//!   are migrated away and inventory-gated),
//! - **#8** the child cannot inherit credentials or authority switches — its
//!   environment is EMPTY plus only the explicit grants,
//! - **#9** an empty `net` fence requires deny-all enforcement. A platform whose
//!   complete network authority is unknown refuses the spawn. Seatbelt admits
//!   deny-all only with its audited, unprivileged kernel network witness,
//! - **#10** where the required kernel enforcement is unavailable the spawn is
//!   **refused**, never silently downgraded to an unconfined run.
//!
//! Linux is the normative fully-supported platform; on a platform that cannot
//! kernel-confine, an `AgentInfluenced` spawn fails closed rather than pretend.
//! ([`ExecOrigin::TrustedInfra`] carries the default floor for the small set of
//! fixed-argv internal helpers that are *not* attacker-influenced; it is here
//! for signature completeness and is not used by the agent-exec paths.)
//!
//! # The per-axis exception (`ExecOrigin::BrokerMediated`, issue #2693)
//!
//! `AgentInfluenced`'s **scalar** `Kernel` floor demands `Kernel` on *every*
//! axis, including `exec`. Under Landlock a restricted `exec` axis can only
//! ever report `Interceptor` — the loader/interpreter trampoline is a
//! documented, permanent residual (agent-bridle `exec-behavior-bound` /
//! ADR 0011 D7), not a bug — so an `AgentInfluenced` spawn with a restricted
//! `exec` scope refuses unconditionally on Linux, for every caller, forever.
//! `NativeGitBroker` hit exactly this: its own
//! host-side re-dispatch of `git` (`exec: Scope::only(["git"])`) always
//! refused, so a governed commit could never land in a default-permission
//! session (#2693).
//!
//! [`ExecOrigin::BrokerMediated`] is the honest per-axis floor for that case:
//! `agent_bridle::EnforcementFloor::CONFINED` (`fs_read`/`fs_write`/`net` =
//! `Kernel`, `exec` = `Interceptor`). It is **not** a widening of
//! `AgentInfluenced` — the filesystem and network axes still fail closed
//! exactly as before. It accepts the Interceptor-level exec residual ONLY
//! where a host-side broker (not the model) already decides, by its own
//! policy, which fixed program and argv may run — `NativeGitBroker`'s
//! `RepositoryProbe` re-dispatch, never a model-chosen command. Recorded as a
//! named deviation: `docs/security/ocap-deviations.md` §
//! `native-git-broker-exec-floor`.
//!
//! # Without the `confine` feature (#3160)
//!
//! A build of newt-core without its `confine` feature does not compile the executor. The
//! names that code outside this module imports stay, as the refusals in `executor_off`:
//! [`ConstrainedExecutor`] refuses every call with [`ExecRefused::ConfinementUnenforceable`]
//! before a scratch directory or a process exists, and the three fence probes report no
//! fence. [`BACKEND_COMPILED`] says which build this is.

use std::path::{Path, PathBuf};
use std::time::Duration;

use newt_policy::caveats::{Caveats, Scope};

#[cfg(feature = "confine")]
mod executor;
#[cfg(not(feature = "confine"))]
mod executor_off;
#[cfg(feature = "confine")]
pub(crate) mod sandbox_policy;

#[cfg(feature = "confine")]
pub use executor::{
    cgroup_subtree_kill_available, kernel_fs_fence_available, net_guard_available,
    ConstrainedExecutor,
};
#[cfg(not(feature = "confine"))]
pub use executor_off::{
    cgroup_subtree_kill_available, kernel_fs_fence_available, net_guard_available,
    ConstrainedExecutor,
};
#[cfg(feature = "confine")]
pub use sandbox_policy::child_network_policy;
#[cfg(feature = "confine")]
pub(crate) use sandbox_policy::runtime_sandbox_policy;

/// The trust class of the code being executed — the axis that decides how hard
/// the executor must confine before it will run anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecOrigin {
    /// The program, its argv, or its behavior is influenced by the model or by
    /// repository-authored content (a build-check command, a formatter, a
    /// roadmap verify string, a model `run_command`). Minted under a `Kernel`
    /// strength floor: the spawn is **refused** if the fs fence cannot be
    /// kernel-enforced (fail-closed, #10).
    AgentInfluenced,
    /// A fixed-argv internal helper the operator authored (not model/repo
    /// influenced). Carries the default strength floor. Reserved for helpers the
    /// spawn inventory classifies `trusted-*`; the attacker-influenced paths
    /// always use [`ExecOrigin::AgentInfluenced`].
    TrustedInfra,
    /// A fixed-program, policy-mediated re-dispatch issued by a HOST-SIDE
    /// broker that already bounds which program/argv may run — not a raw
    /// model `run_command` (see the module doc's "per-axis exception").
    /// Minted under `agent_bridle::EnforcementFloor::CONFINED`: `fs`/`net`
    /// still require `Kernel` (fail-closed, #10 unchanged), `exec` accepts
    /// the `Interceptor` tier Landlock actually provides. The native Git
    /// broker and fixed shepherd scripts use this floor. A user-tool
    /// bootstrap must additionally install its kernel filter before
    /// accepting input (see `newt_policy::tool_filter`).
    BrokerMediated,
}

/// The network floor a confined child runs under. The `Caveats.net` allow-list
/// is a hostname-level intent; this decides the *kernel* mechanism that backs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetGrant {
    /// The child's `Caveats.net` is honored by whatever the fs/net sandbox
    /// provides (Landlock TCP-deny, Seatbelt SBPL, …) with no extra floor. The
    /// historical default — kept for spawns that are not yet migrated to the
    /// full egress floor.
    #[default]
    Unrestricted,
    /// **Deny all egress**, by the strongest kernel mechanism the platform has:
    ///
    /// * **Linux** — the child is wrapped in `newt-net-guard`, which installs
    ///   the seccomp `socket()`-family deny (TCP/UDP/DNS/raw) *in addition to*
    ///   the inherited Landlock fs fence. Deny-all build requests instead
    ///   establish private loopback together with the filesystem fence before
    ///   this helper runs, retaining both denials if namespace setup fails.
    /// * **macOS** — the child's `net` caveat is narrowed to deny-all. Seatbelt
    ///   must supply Bridle's kernel network witness for the audited pipe/null,
    ///   unprivileged launch shape. Missing backend or witness refuses before
    ///   spawn; backend availability alone never establishes the floor.
    ///
    /// On a platform with neither floor the spawn is **refused**
    /// (`ExecRefused::ConfinementUnenforceable`), never run with a weaker net
    /// floor — and macOS refuses the same way if the Seatbelt backend
    /// (`sandbox-exec`) is unavailable.
    DenyAll,
}

/// A fully-specified request to run one confined subprocess. Every field is
/// explicit: there is no ambient default that could widen the child's
/// authority. The child starts env-EMPTY — [`env`](Self::env) grants are the
/// child's *entire* environment.
#[derive(Debug, Clone)]
// Without `confine` no executor reads `origin`, `program`, `args`, `cwd`, `net_grant`,
// `net_guard_bin`, `timeout` or `output_tail`. The unit tests read `origin`, `args`,
// `net_grant`, `timeout` and `output_tail`, so `program`, `cwd` and `net_guard_bin` are
// unread in a test build too: the expectation holds in every build without `confine`.
#[cfg_attr(
    not(feature = "confine"),
    expect(dead_code, reason = "only the executor reads the spawn description")
)]
pub struct ExecRequest {
    origin: ExecOrigin,
    program: String,
    args: Vec<String>,
    cwd: PathBuf,
    caveats: Caveats,
    fs_bindings: crate::launch_authority::LaunchFsBindings,
    env: Vec<(String, String)>,
    input: Option<PipedInput>,
    /// The kernel network floor (see [`NetGrant`]).
    net_grant: NetGrant,
    /// Only build_tool_request may select the private build-isolation mechanism.
    private_build_isolation: bool,
    toolchains_pending: bool,
    toolchains: Vec<crate::toolchains::Admission>,
    /// Explicit path to the `newt-net-guard` wrapper (tests set this; production
    /// resolves it next to the running executable). Only consulted for
    /// [`NetGrant::DenyAll`].
    net_guard_bin: Option<PathBuf>,
    /// A wall-clock bound on the child. `None` = unbounded (the historical
    /// behavior, kept for long legitimate builds). When set, the executor
    /// SIGKILLs the child's whole process group at the deadline so a hostile
    /// child cannot hang the harness indefinitely.
    timeout: Option<Duration>,
    /// See [`ExecRequest::keep_output_tail`].
    output_tail: Option<usize>,
    /// Per-run scratch directories (a build's `TMPDIR`): created fresh and
    /// owner-only just before spawning, removed when the run ends, so building
    /// a request never touches the filesystem.
    scratch_dirs: Vec<PathBuf>,
    /// Roots contributed ONLY by Build scratch, in fs_read/fs_write order.
    /// Approval keeps these stable; spawn replaces them with acquired runs.
    /// An independently granted input at the same root must never be removed.
    build_scratch_grants: [Option<String>; 2],
    /// Read roots the caller holds as directory descriptors: the Landlock
    /// fence anchors on them instead of re-opening the root by path.
    held_read_roots: Vec<crate::sandbox_seam::HeldReadRoot>,
}

#[derive(Clone)]
struct PipedInput(std::sync::Arc<[u8]>);

impl std::fmt::Debug for PipedInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PipedInput").field(&self.0.len()).finish()
    }
}

impl ExecRequest {
    /// Deliver an already bounded request privately on stdin, never on argv.
    pub(crate) fn with_input(mut self, bytes: Vec<u8>) -> Self {
        self.input = Some(PipedInput(bytes.into()));
        self
    }

    /// A request to run `program` with `args` in `cwd`, confined by `caveats`.
    /// The environment starts empty; add grants with [`env`](Self::env).
    #[must_use]
    pub fn new(
        origin: ExecOrigin,
        program: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
        cwd: impl Into<PathBuf>,
        caveats: Caveats,
    ) -> Self {
        let mut fs_bindings = crate::launch_authority::LaunchFsBindings::current();
        fs_bindings.retain(&caveats);
        Self {
            origin,
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: cwd.into(),
            caveats,
            fs_bindings,
            env: Vec::new(),
            input: None,
            timeout: None,
            output_tail: None,
            net_grant: NetGrant::Unrestricted,
            private_build_isolation: false,
            toolchains_pending: false,
            toolchains: Vec::new(),
            net_guard_bin: None,
            scratch_dirs: Vec::new(),
            build_scratch_grants: [None, None],
            held_read_roots: Vec::new(),
        }
    }

    /// Anchor the fence's read rules for these roots on the descriptors the
    /// caller holds ([`crate::sandbox_seam::HeldReadRoot`]), so a root swapped at
    /// its pathname after the caller's check is outside the fence. Each root
    /// must also be in `caveats.fs_read`; this changes how the fence is
    /// built, never what is admitted.
    #[must_use]
    pub fn held_read_roots(
        mut self,
        roots: impl IntoIterator<Item = crate::sandbox_seam::HeldReadRoot>,
    ) -> Self {
        for root in roots {
            #[cfg(feature = "confine")]
            self.retain_build_read_input(root.provenance());
            self.held_read_roots.push(root);
        }
        self
    }

    /// Admit the startup policy against ALL current model writes, in the host.
    /// Neither the worker nor child environment participates in this decision.
    pub fn with_operator_toolchains(
        self,
        model_writes: &Scope<String>,
    ) -> Result<Self, ExecRefused> {
        if !self.private_build_isolation {
            return Err(ExecRefused::Authorize(
                "toolchains require the build lane".into(),
            ));
        }
        let writes = match (model_writes, &self.caveats.fs_write) {
            (Scope::Only(session), Scope::Only(build)) => {
                Scope::only(session.iter().chain(build).cloned())
            }
            _ => Scope::All,
        };
        let admitted = crate::toolchains::admit(&writes).map_err(|e| {
            ExecRefused::Authorize(format!("toolchains refused before spawn: {e:#}"))
        })?;
        let (evidence, held) = admitted.into_iter().unzip();
        self.install_toolchains(evidence, held)
    }

    pub(crate) fn install_toolchains(
        mut self,
        evidence: Vec<crate::toolchains::Admission>,
        held: Vec<crate::sandbox_seam::HeldReadRoot>,
    ) -> Result<Self, ExecRefused> {
        if !evidence.is_empty() {
            let old = self
                .env
                .iter()
                .rev()
                .find(|(key, _)| key == "PATH")
                .map(|(_, value)| value.as_str())
                .unwrap_or("");
            let paths = bins_first(
                evidence.iter().map(|entry| PathBuf::from(&entry.bin)),
                std::env::split_paths(old),
            );
            let path =
                std::env::join_paths(paths).map_err(|e| ExecRefused::Authorize(e.to_string()))?;
            self.env.retain(|(key, _)| key != "PATH");
            self.env
                .push(("PATH".into(), path.to_string_lossy().into_owned()));
            for entry in &evidence {
                self.retain_build_read_input(&entry.root);
            }
            if let Scope::Only(reads) = &mut self.caveats.fs_read {
                reads.extend(evidence.iter().map(|entry| entry.root.clone()));
            }
        }
        self.held_read_roots.extend(held);
        self.toolchains = evidence;
        self.toolchains_pending = false;
        Ok(self)
    }

    #[cfg(feature = "confine")]
    pub(crate) fn require_toolchain_admission(&self) -> Result<(), ExecRefused> {
        if self.toolchains_pending {
            return Err(ExecRefused::Authorize(
                "toolchains require host admission against session writes before spawn".into(),
            ));
        }
        Ok(())
    }

    /// Immutable host evidence, never reconstructed from child output.
    pub fn toolchains(&self) -> &[crate::toolchains::Admission] {
        &self.toolchains
    }

    /// Add validated build metadata reads together with their held objects.
    /// Plain caveats alone cannot carry descriptor-bound authority.
    #[must_use]
    pub fn with_build_git_reads(self, workspace: &Path) -> Self {
        let (paths, held) = crate::git_hardening::build_reads::build_git_reads(workspace);
        self.with_build_git_reads_from(paths, held)
    }

    fn with_build_git_reads_from(
        mut self,
        mut paths: Vec<String>,
        held: Vec<crate::sandbox_seam::HeldReadRoot>,
    ) -> Self {
        // Compare against the original grant so external common/admin roots
        // retain both descriptors, regardless of discovery order.
        // Scratch approval is not an input read grant: metadata beneath it
        // must survive the later narrowing, even if the stable parent covers it.
        let mut inputs = self.caveats.fs_read.clone();
        if let (Scope::Only(reads), Some(scratch)) = (&mut inputs, &self.build_scratch_grants[0]) {
            reads.remove(scratch);
        }
        paths.retain(|path| !newt_policy::caveats::covers_path(&inputs, path));
        for path in &paths {
            self.retain_build_read_input(path);
        }
        if let Scope::Only(reads) = &mut self.caveats.fs_read {
            // Held roots require exact fs_read membership at spawn admission.
            #[cfg(feature = "confine")]
            self.held_read_roots.extend(
                held.into_iter()
                    .filter(|root| paths.iter().any(|path| path == root.provenance())),
            );
            #[cfg(not(feature = "confine"))]
            let _ = held;
            reads.extend(paths);
        }
        self
    }

    #[cfg(feature = "confine")]
    pub(crate) fn build_held_read_roots(&self) -> Vec<crate::sandbox_seam::HeldReadRoot> {
        let roots = self.held_read_roots.clone();
        // Retain the host handles in the request, but Seatbelt can only bind
        // paths. The admission report discloses that existing platform limit.
        #[cfg(target_os = "macos")]
        let roots = roots
            .into_iter()
            .filter(|root| {
                !self
                    .toolchains
                    .iter()
                    .any(|entry| entry.root == root.provenance())
            })
            .collect();
        roots
    }

    #[cfg(feature = "confine")]
    pub(crate) fn sandbox_policy(&self) -> agent_bridle::SandboxPolicy {
        if self.private_build_isolation && self.net_grant == NetGrant::DenyAll {
            sandbox_policy::build_sandbox_policy(&self.caveats.net)
        } else {
            runtime_sandbox_policy()
        }
    }

    /// Give the run a private scratch `dir`: created just before spawning
    /// (owner-only, refused if anything already exists there, symlink
    /// included) and removed when the run ends. See `ScratchDir`.
    #[must_use]
    pub fn scratch_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.scratch_dirs.push(dir.into());
        self
    }

    /// Set the kernel network floor. [`NetGrant::DenyAll`] wraps the child in
    /// `newt-net-guard` (seccomp egress deny); if that floor cannot be
    /// established the spawn is refused.
    #[must_use]
    pub fn net_grant(mut self, grant: NetGrant) -> Self {
        self.net_grant = grant;
        self
    }

    /// Override the `newt-net-guard` binary path (tests point this at the
    /// Cargo-built guard; production resolves it next to the executor binary).
    #[must_use]
    pub fn net_guard_bin(mut self, path: impl Into<PathBuf>) -> Self {
        self.net_guard_bin = Some(path.into());
        self
    }

    /// Bound the child to `duration` of wall-clock time. At the deadline the
    /// executor SIGKILLs the child's entire process group and returns with
    /// [`ConfinedOutput::timed_out`] set — a hostile child that hangs (or spins)
    /// cannot stall the harness. Unset by default (unbounded, for long builds).
    #[must_use]
    pub fn timeout(mut self, duration: Duration) -> Self {
        self.timeout = Some(duration);
        self
    }

    /// Keep only the last `bytes` of each of the child's output streams. Both
    /// are still read to their end, so the child never blocks on a full pipe;
    /// what is older than the tail is dropped as it is read, so a child that
    /// prints without end cannot grow this process's memory. Unset by default
    /// (everything is kept).
    #[must_use]
    pub fn keep_output_tail(mut self, bytes: usize) -> Self {
        self.output_tail = Some(bytes);
        self
    }

    /// Grant one environment variable to the child. Absent any grant the child
    /// runs with an EMPTY environment — no inherited credentials or authority
    /// switches (#8).
    #[must_use]
    pub fn env(mut self, key: impl Into<String>, val: impl Into<String>) -> Self {
        self.env.push((key.into(), val.into()));
        self
    }

    /// Grant several environment variables at once.
    #[must_use]
    pub fn envs(mut self, vars: impl IntoIterator<Item = (String, String)>) -> Self {
        self.env.extend(vars);
        self
    }

    /// The environment grants (test/inspection accessor). This is the child's
    /// entire environment — anything not listed here is unset in the child.
    #[must_use]
    pub fn env_grants(&self) -> &[(String, String)] {
        &self.env
    }

    /// The prepared approval authority, stable across runs of this Build.
    /// The internal scratch partition is narrowed only at the spawn boundary.
    #[must_use]
    pub fn caveats(&self) -> &Caveats {
        &self.caveats
    }

    fn retain_build_read_input(&mut self, path: &str) {
        if self.build_scratch_grants[0].as_deref() == Some(path) {
            self.build_scratch_grants[0] = None;
        }
    }

    /// Add the stable approval partition, recording which roots were added
    /// solely for scratch rather than already present as independent inputs.
    fn with_build_scratch_partition(mut self) -> Self {
        let partition = self.scratch_dirs[0]
            .parent()
            .expect("a run has a partition")
            .to_string_lossy()
            .into_owned();
        for (scope, scratch) in [&mut self.caveats.fs_read, &mut self.caveats.fs_write]
            .into_iter()
            .zip(&mut self.build_scratch_grants)
        {
            if let Scope::Only(paths) = scope {
                if paths.insert(partition.clone()) {
                    *scratch = Some(partition.clone());
                }
            }
        }
        self
    }

    /// Project approval into this spawn only, after acquiring its run leases.
    /// Never expose this transient fence to approval caches or later requests.
    #[cfg(any(test, feature = "confine"))]
    pub(crate) fn spawn_caveats(&self, scratch: &[PathBuf]) -> Caveats {
        let mut caveats = self.caveats.clone();
        for (scope, partition) in [&mut caveats.fs_read, &mut caveats.fs_write]
            .into_iter()
            .zip(&self.build_scratch_grants)
        {
            if let (Scope::Only(paths), Some(partition)) = (scope, partition) {
                paths.remove(partition);
                paths.extend(
                    scratch
                        .iter()
                        .filter(|run| run.parent() == Some(Path::new(partition)))
                        .map(|run| run.to_string_lossy().into_owned()),
                );
            }
        }
        caveats
    }

    /// Only acquired build leases may identify empty private scratch. Never
    /// derive this exemption from the child's environment or a path pattern.
    #[cfg(feature = "confine")]
    pub(crate) fn private_build_scratch(&self, scratch: &[ScratchDir]) -> Vec<PathBuf> {
        if self.private_build_isolation {
            scratch.iter().map(|lease| lease.path.clone()).collect()
        } else {
            Vec::new()
        }
    }

    /// Acquire this request's private scratch only after admission. The guards
    /// keep the same cleanup lifetime for native argv and confined shell runs.
    #[cfg(feature = "confine")]
    pub(crate) fn prepare_scratch(&self) -> std::io::Result<Vec<ScratchDir>> {
        self.scratch_dirs
            .iter()
            .map(|dir| {
                crate::scratch::validate_build_grant(dir, &self.caveats.fs_write)?;
                ScratchDir::create(dir)
            })
            .collect()
    }
}

/// Why a confined spawn did not run. Every variant is a refusal to weaken the
/// claim: the executor never falls back to an unconfined run.
#[derive(Debug)]
pub enum ExecRefused {
    /// The fence could not be kernel-enforced on this platform/kernel, so the
    /// spawn was refused rather than run unconfined (#10). Carries the honest
    /// reason from `agent-bridle`; a build without the `confine` feature carries
    /// `CONFINE_OFF_REASON` instead.
    ConfinementUnenforceable(String),
    /// The gate refused to mint the confinement (e.g. the program is outside the
    /// exec allow-list, or the call budget is exhausted).
    Authorize(String),
    /// The program was confined successfully but the OS failed to start or wait
    /// on it (spawn error, I/O error draining its output).
    Spawn(std::io::Error),
}

impl std::fmt::Display for ExecRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConfinementUnenforceable(why) => write!(
                f,
                "refused (fail-closed): confinement cannot be kernel-enforced here — {why}"
            ),
            Self::Authorize(why) => write!(f, "refused: {why}"),
            Self::Spawn(e) => write!(f, "confined spawn failed: {e}"),
        }
    }
}

impl std::error::Error for ExecRefused {}

/// Whether this build compiled the confinement backend: newt-core's `confine` feature is on,
/// as it is by default. Without it [`ConstrainedExecutor`] refuses every call (#3160).
pub const BACKEND_COMPILED: bool = cfg!(feature = "confine");

/// The reason a build without the backend gives: in the refusal [`ConstrainedExecutor`]
/// returns and in the OCAP verdict on the executor.
pub(crate) const CONFINE_OFF_REASON: &str =
    "this build has no confinement backend (cargo feature `confine` is off)";

/// The refusal [`ConstrainedExecutor`] returns without the backend. The one place it is built.
pub(crate) fn off_refusal() -> ExecRefused {
    ExecRefused::ConfinementUnenforceable(CONFINE_OFF_REASON.to_owned())
}

/// Refuse before a caller requests authority or prepares files for an unavailable backend.
pub(crate) fn require_backend() -> Result<(), ExecRefused> {
    if BACKEND_COMPILED {
        Ok(())
    } else {
        Err(off_refusal())
    }
}

/// The result of a completed confined run: the child's exit outcome, its
/// captured output, and the OS sandbox that was ACTUALLY applied (honest — never
/// over-claimed; [`crate::sandbox_seam::SandboxKind::None`] means advisory only).
#[derive(Debug)]
pub struct ConfinedOutput {
    /// Host-verified configured runtime closures, separate from child output.
    pub toolchains: Vec<crate::toolchains::Admission>,
    /// True iff the child exited with a success status.
    pub success: bool,
    /// The exit code, if the process exited with one.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// The OS sandbox actually applied to the child.
    pub sandbox_kind: crate::sandbox_seam::SandboxKind,
    /// True iff the child hit its [`ExecRequest::timeout`] and was killed. A
    /// timed-out run is never reported as `success`.
    pub timed_out: bool,
}

#[cfg(target_os = "windows")]
pub(crate) struct WindowsJob {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(target_os = "windows")]
impl WindowsJob {
    #[cfg(feature = "confine")]
    fn for_child(child: &agent_bridle::ConfinedProcess) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        Self::for_process(child.as_raw_handle())
    }

    pub(crate) fn for_process(process: std::os::windows::io::RawHandle) -> Option<Self> {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        // SAFETY: all pointers are null or point to initialized Win32 structs for
        // the duration of the call. The returned handle is owned by `WindowsJob`.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return None;
        }

        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` has the exact type requested by
        // `JobObjectExtendedLimitInformation`.
        let configured = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } != 0;
        if !configured {
            // SAFETY: `handle` is a live handle returned by CreateJobObjectW.
            unsafe {
                CloseHandle(handle);
            }
            return None;
        }

        let process = process as HANDLE;
        // SAFETY: both handles are live. Failure is possible when the host has
        // already assigned the process to a non-breakaway job; in that case the
        // executor keeps the immediate-child kill fallback.
        let assigned = unsafe { AssignProcessToJobObject(handle, process) } != 0;
        if !assigned {
            // SAFETY: `handle` is a live handle returned by CreateJobObjectW.
            unsafe {
                CloseHandle(handle);
            }
            return None;
        }

        Some(Self { handle })
    }

    #[cfg(feature = "confine")]
    fn terminate(&self) {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        // SAFETY: `handle` is owned by this RAII wrapper. Termination is
        // best-effort; an already-empty job simply reports failure, which is fine.
        unsafe {
            let _ = TerminateJobObject(self.handle, 1);
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for WindowsJob {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        // KILL_ON_JOB_CLOSE makes a dropped job object a final cleanup sweep.
        // SAFETY: `handle` is owned by this wrapper.
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

/// SIGKILL an entire process group (`pgid`). Best-effort: `ESRCH` (the group is
/// already gone) is fine. On non-unix this is a no-op — the confined executor is
/// the Linux-normative path; other platforms fail closed before reaching here.
/// Public so the eval harness's unconfined runner reaps with the same call.
#[cfg(unix)]
pub fn kill_process_group(pgid: u32) {
    // SAFETY: `killpg` with a valid pgid and SIGKILL has no memory effects; a
    // stale pgid returns ESRCH which we ignore.
    unsafe {
        let _ = libc::killpg(pgid as libc::pid_t, libc::SIGKILL);
    }
}

mod exec_fences;
#[allow(unused_imports)]
pub(crate) use exec_fences::developer_exec_twins;
#[cfg(target_os = "macos")]
#[allow(unused_imports)]
pub(crate) use exec_fences::developer_tool_directory;
#[cfg(any(test, feature = "confine"))]
pub(crate) use exec_fences::exec_grant_companions;
#[cfg(target_os = "macos")]
#[allow(unused_imports)]
pub(crate) use exec_fences::selected_developer_directory;
#[allow(unused_imports)]
use exec_fences::{cargo_home_fetch_write_roots, toolchain_request};
#[allow(unused_imports)]
pub use exec_fences::{dependency_fetch_request, workspace_confined_caveats};

/// Names the build fence can supply, including host-dependent tool homes.
/// Reset these at the actual spawn, including when the host supplied no value.
pub(crate) const BUILD_ENV_PINS: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "TMP",
    "TEMP",
    "CARGO_TARGET_DIR",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "SDKROOT",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "CARGO_NET_OFFLINE",
];
pub(crate) fn is_build_env_pin(name: &str) -> bool {
    BUILD_ENV_PINS
        .iter()
        .any(|key| name.eq_ignore_ascii_case(key))
}

/// Prepare a build under the existing calibrated fence. Resolve operator
/// tool homes before replacing HOME; no shell credentials or global target /
/// compiler-cache authority are inherited. Cargo build scripts and tests inherit
/// the same kernel fence as the compiler.
/// `network` is the caller's existing operator-granted scope, never authority
/// acquired by approving a build. Host lists narrow to deny-all for the child,
/// just as in ordinary dispatch; the caller's session authority is unchanged.
#[must_use]
pub fn build_tool_request(
    workspace: &Path,
    cwd: &Path,
    program: impl Into<String>,
    args: impl IntoIterator<Item = impl Into<String>>,
    network: &Scope<String>,
) -> ExecRequest {
    let net = newt_policy::caveats::spawn_net_scope(network);
    let net_grant = if net == Scope::none() {
        NetGrant::DenyAll
    } else {
        NetGrant::Unrestricted
    };
    let mut request = toolchain_request(
        ExecOrigin::AgentInfluenced,
        workspace,
        cwd,
        program,
        args,
        |_| {
            let mut caveats = build_caveats_with_scratch_root(workspace, &[], None);
            caveats.net = net;
            caveats
        },
    )
    .net_grant(net_grant)
    .env("CARGO_NET_OFFLINE", "true")
    .with_build_scratch_partition();
    request.private_build_isolation = true;
    request.toolchains_pending = crate::toolchains::requires_admission();
    request
}

mod scratch;
#[cfg(any(test, feature = "confine"))]
#[allow(unused_imports)]
pub(crate) use scratch::ScratchDir;
#[cfg(any(test, feature = "confine"))]
pub use scratch::SessionScratchDir;
#[allow(unused_imports)]
pub use scratch::{build_scratch_dir, build_scratch_root};
#[allow(unused_imports)]
use scratch::{operator_build_scratch_root, scratch_dir_under};

/// The crates.io hosts `cargo fetch` reaches: the sparse index and the
/// download CDN. These are the destinations the dependency-fetch gate asks for.
pub const CRATES_IO_FETCH_HOSTS: &[&str] = &["index.crates.io", "static.crates.io"];

mod build_caveats;
#[cfg(target_os = "macos")]
#[allow(unused_imports)]
use build_caveats::selected_macos_sdk;
#[allow(unused_imports)]
pub(crate) use build_caveats::{bins_first, build_base_path};
#[allow(unused_imports)]
use build_caveats::{
    build_caveats_with_scratch, build_caveats_with_scratch_root, build_tool_read_roots,
    cargo_home_read_roots, operator_tool_home,
};
#[allow(unused_imports)]
pub use build_caveats::{
    build_tool_caveats, build_tool_caveats_with_writes, configured_build_caveats,
    toolchain_read_roots,
};

/// Build-tool exec names whose grant carries the toolchain read roots and, in
/// the TUI danger table, is covered by an existing session build grant —
/// pure DATA (three-Cs), not a `match` arm, so a new build tool is a data
/// edit. Compared against the target's file-name component, so a pathful
/// `/usr/bin/cargo` matches too.
pub const BUILD_TOOL_EXEC: &[&str] = &["cargo", "just", "make"];

/// Is `target` a build-tool exec name (see [`BUILD_TOOL_EXEC`])? Compares the
/// file-name component, matching the danger table's `is_interpreter` convention.
#[must_use]
pub fn is_build_tool_exec(target: &str) -> bool {
    let trimmed = target.trim();
    let name = Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(trimmed);
    BUILD_TOOL_EXEC.contains(&name)
}

#[cfg(test)]
mod tests;

#[cfg(all(test, target_os = "linux", feature = "confine"))]
#[path = "confined_exec_git_tests.rs"]
mod git_read_race_tests;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:08 EST | Date: 2026-12-25
