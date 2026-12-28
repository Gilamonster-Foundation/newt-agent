# OCAP deviation register & ratchet

**Status:** Mechanism + living register (2026-06-16). The disciplined way to take
practical caveats for function while guaranteeing a guided, *enforced* path back to the
full object-capability vision. Seeded from the captured-shell threat model
([`../design/captured-shell-ocap.md`](../design/captured-shell-ocap.md) §4) and the
authority plane of [`../design/centaur-swarm-architecture.md`](../design/centaur-swarm-architecture.md).

## 1. The mechanism

We will ship before OCAP is fully enforced. The rule that lets us do so *without lying
about security* — and it reuses the `meet`-only Caveat algebra the threat model found
sound:

> **Effective authority = `meet`( the human's grant , what the currently-verified
> invariants can actually enforce ).**

- Every **dangerous capability** declares the OCAP **invariants** it requires.
- At runtime, newt **verifies** which invariants hold (a checker returns
  `verified | absent` + evidence).
- A capability is available **iff all** its invariants verify; otherwise it is
  **fail-closed OFF**, with an honest banner (`#73` pattern) — never silently insecure.
- A **deviation** is an invariant currently *absent*. While it is open, the system
  **caveats its own authority down** (refuses the dependent capabilities) to match what it
  can actually enforce. *"The harness only stamps what it can enforce."*
- **Closing** a deviation (building + verifying the invariant) removes a self-caveat and
  **unlocks** its capabilities — raising the ceiling **toward, never above** the human's
  grant.

This is a **ratchet**: invariants close, never silently re-open; the effective ceiling
rises monotonically; **zero deviations = full OCAP = full function.** A deviation is, quite
literally, an OCAP *caveat* the system applies to itself — so the compromise is bounded **by
construction** (the dangerous path is structurally unreachable), not by discipline.

## 2. Enforcement (the ratchet gate)

A deviation is only real if the system *enforces* the bound. Two enforcement points:

- **Runtime:** at the point a dangerous capability would be exercised, check its invariants;
  if any is absent, **deny** + banner. (e.g. `seed_live_credential()` refuses unless
  `verify_b1()` passes.)
- **CI — `just ocap-check`** (the analog of `cov-ci`): **fails** if
  (a) any dangerous capability is reachable without its required invariants verified;
  (b) a registered deviation lacks a compensating control or a closure criterion;
  (c) a previously-verified invariant regressed to absent (the ratchet — no silent
  backslide); or
  (d) a capability is enabled whose deviation is still open.
  This register is the source of truth; CI makes convergence enforceable, not aspirational.

## 3. Entry format

```
### <id>
- Invariant (ideal):        <the OCAP invariant being violated>
- Practical caveat (now):   <what we actually do>
- Residual:                 <honest severity, from the threat model>
- Disabled while open:      <the dangerous capabilities fail-closed OFF — the BOUND>
- Compensating controls:    <what else bounds the residual>
- Closure criterion:        <the concrete, runtime-verifiable condition that retires it>
- Ratchet guard:            <the test/assertion that it can't widen + stays gated>
- Status / owner / review-by
```

## 4. The register (seeded — open deviations)

| id | invariant | residual | disabled while open |
|---|---|---|---|
| `governed-push-macos-copy-fence-path-bound` | the confined copy's read fence anchors on the held root objects | 🟠 ACTIVE (macos) | (macOS-only, residual #8: Seatbelt admits paths, so a root swapped between the identity check and the profile may be read by the confined fetch; what is pushed is fixed by oid. Linux anchors on the held descriptors) |
| `confine-off-build` | compiled backend available for confinement | 🟠 ACTIVE (explicit optional build) | confined executor and shell routes unavailable; host bypass remains explicitly authorized |
| `b1-os-isolation` | OS isolation + egress proxy | 🟡 GATED | live credentials, untrusted-remote voices (UNREACHABLE) |
| `local-deputy-egress` | no indirect egress via a host AF_UNIX / Windows named-pipe deputy | 🟠 ACTIVE (linux/windows) / 🟢 DENIED (macos) | (a confinement limitation on run_command/build/crew — not a gated capability) |
| `mach-xpc-ambient-deputy` | no indirect authority via an ambient host Mach/XPC service (macOS) | 🟡 NARROWED (macos: deny-all/direct-denied net closed) / 🟠 ACTIVE (macos: loopback/host-grant net) | (a Seatbelt confinement limitation on run_command/build/crew — not a gated capability) |
| `windows-inheritable-handle-leak` | no ambient inherited OS object handles cross into an AppContainer child | 🟠 ACTIVE (Windows) | (a Windows confinement limitation on attacker-exec children — not a gated capability) |
| `windows-shelltool-env-inheritance` | confined Windows `run_command` children start from an explicit env allow-list, not the Newt parent's ambient env | ✅ CLOSED (agent-bridle 0.8.0-rc.4) | — |
| `windows-appcontainer-exec-allowlist` | a restricted exec grant (`exec = { only = [...] }`) is enforced on every platform | 🟡 FAIL-CLOSED (Windows) | allowlisted `newt-mcp-server` `shell_run` is refused on Windows |
| `unconfined-fallback-on-missing-backend` | attacker-exec refuses (never runs advisory) when the native fs/net backend is unavailable | 🟠 ACTIVE | (run_command advisory-fallback; fixed by a per-axis bridle strength floor) |
| `disclosure-gate-live-path` | tool-derived text value-filtered before it reaches the model, at every funnel | 🟢 closed | (a NEW model-ingress path added without routing through a funnel — guarded by the convergence audit) |
| `exec-behavior-bound` | exec bound to resolved-path behavior tier | 🟠 high | (bounded by `b1`) |
| `native-git-broker-exec-floor` | `NativeGitBroker`'s own `git` re-dispatch exec axis is kernel-enforced | 🟡 BOUNDED | (native Git broker operations only; fs/net stay Kernel — #2693, #3273) |
| `fs-canonical-containment` | object-bound fs (`openat2 RESOLVE_BENEATH`; macOS `O_NOFOLLOW` fd walk) | 🟢 closed (Linux) / 🟡 partial (macOS) | (macOS: `find_root_contained` and the `newt-tools` applier stay lexical; other platforms: lexical fallback) |
| `sod-proposer-not-worker` | cryptographic proposer ≠ worker | 🟠 high | auto-apply of any proposed policy |
| `mcp-under-leash` | every MCP call mediated at call time (witness-typed leash; authority = structural grant, never the tool name; no-persona ≠ unrestricted) | 🟢 closed | (credential broker → `b1`; per-call budget = follow-on) |
| `mcp-config-admission` | untrusted/disabled MCP config cannot spawn or dial | 🟢 closed (fail-closed) | admitting an untrusted server without out-of-repo approval |
| `acp-worker-fs-scope` | worker fs attenuated to the session workspace (caveat fence + object-bound) | 🟢 closed | (fence active; non-Linux keeps the lexical-prefix fallback) |
| `acp-worker-debug-authority` | no production worker dispatches under `Caveats::top()` without a signed operator key | 🟢 closed (compile-gated) | a production build reaching the unbounded-authority fallback |
| `config-plane-provenance` | an untrusted project `.newt/config.toml` cannot grant exec / endpoint (control-plane) authority | 🟢 closed (fail-closed) | (overlay stripped; ambient `./newt.toml` base control-plane strip = tracked follow-up) |
| `noninteractive-launch-policy` | `--non-interactive` changes interaction only; OCAP-off host exec is an explicit opt-in; authority resolved once, cannot widen from later env | 🟢 closed | (authority is a frozen `LaunchAuthority`; a new deep `env::var` authority read re-opens it — gated) |
| `p4-constrained-executor` | all attacker-influenced subprocess creation routes through one confined executor (kernel-backed, fail-closed) + host-shell child stripped of newt's control plane | 🟢 closed (migration+confinement+#8) | (a new `agent-exec-todo-p4` spawn site, or the yolo lane ceasing to strip the control plane — both ratchet-guarded); process-tree-cancel bounded by `b1` |
| `git-confused-deputy` | every harness `git` subprocess disarms the repo's config-based code-execution gadgets (`core.fsmonitor`, hooks, `diff.external`/`textconv`, pager, sshCommand) | 🟢 closed | (a raw `Command::new("git")` in the workspace re-introduced without `hardened_git`) |
| `posture-report-honesty` | every security-posture surface is DERIVED from the same `verify_*` invariants the gates enforce, never independent prose | 🟢 closed | (a posture surface that asserts a claim the verifiers don't back — a report/enforcement drift) |
| `platform-capability-ceiling` | an unsupported/unverified platform reports each guarantee as `unsupported` and REFUSES operations needing it — never a Linux-equivalent OCAP claim | 🟢 closed | (a non-Linux build silently claiming a kernel-backed guarantee it cannot provide) |
| `dependency-fetch-egress` | a networked child's host allow-list is kernel-enforced | 🟠 ACTIVE (operator-gated) | the build lane's `cargo fetch --locked` without the operator's `net` grant for the crates.io hosts |
| `flock-member-authority-snapshot` | narrowing a session's authority reaches every live delegate | 🟠 ACTIVE | nothing re-grants a running member; a member started after a narrowing gets the narrowed snapshot |

### confine-off-build
- **Invariant (ideal):** operations requiring confinement have a compiled backend
  and report only enforcement they can deliver.
- **Practical caveat (now):** `newt-core` can be built without its default-on
  `confine` feature. Its selected normal/build closure contains no agent-bridle-core,
  agent-bridle-tool-shell or the agent-bridle facade without `confine`; small leaf
  crates such as agent-bridle-fdguard may be shared. This does not assert the runtime OCAP bypass (R1).
- **Residual:** a deliberately selected optional build posture provides no
  confined executor or shell backend. Explicit OCAP-off host execution is
  unconfined; full access or selecting Host alone does not authorize it. Core's
  catalog can still advertise operations it will refuse. Default backend
  advisory residuals and the MCP crates' separate feature contracts remain.
- **Disabled while open:** every `ConstrainedExecutor` call and command reaching
  the confined shell route refuses; executor-backed builds and `move_from`
  cannot execute. Governed Git brokers and all their preflights are absent.
  OCAP-on commits retain the no-broker refusal; other shell commands refuse at
  the boundary. Earlier built-ins/native routes retain their own checks.
- **Compensating controls:** an explicit launch-time bypass, no broker/lease,
  and a permitting exec floor are still required for the host route. The
  executor verifier reports Absent, its probes are false, and core's owned
  web/file/policy/descriptor operations retain their independent checks.
- **Closure criterion:** this remains active while optional backend absence is
  supported; enable `confine` to restore the backend, whose runtime guarantees
  and residuals must still be evaluated independently.
- **Ratchet guard:** `newt-core/tests/closure_ledger.rs` (two absence selections,
  default positive control, all direct metadata rows), the core `confine_off`
  tests and their nonignored count guard, `constrained_executor_truth.rs`, and
  `confine_gate_parity_ratchet.rs`. See
  [the feature decision](../decisions/confine_feature.md).
- **Status:** OPEN — deliberate optional posture, not a closed kernel guarantee;
  owner: confinement maintainers; review-by: any feature or shell-route change.

### b1-os-isolation
- **Invariant (ideal):** uid-namespace + Landlock fs + seccomp + default-deny netns + an
  egress proxy that is the *only* egress (DNS included).
- **Practical caveat (now):** the DIRECT-egress floor is **complete on every live attacker
  path** — `run_command` (agent-bridle 0.7.15 `ChildNetworkPolicy::DenyDirect`) and the
  `ConstrainedExecutor` callers (build_check / crew, `NetGrant::DenyAll`) both spawn under the
  seccomp `socket()`-family egress deny (TCP+UDP+DNS+raw) beneath the Landlock fs fence, **by
  default and fail-closed**. TWO gaps remain, both closed by the deferred netns / mediated-egress
  floor (#1599): (1) the CREDENTIAL-bearing broker (a seeded token presented to authorized outbound
  requests, the box unable to exfiltrate it) — gated here; and (2) INDIRECT egress via a host
  AF_UNIX deputy (the seccomp floor allows AF_UNIX and Landlock does not govern unix-socket
  `connect`) — a REACHABLE residual tracked as `local-deputy-egress`.
- **Residual:** 🟡 — a hostile child can no longer create a DIRECT off-box socket (denied on every
  path); it can still reach a local AF_UNIX deputy (`local-deputy-egress`);
  the residual is only the unbuilt broker that would make seeding a LIVE credential safe.
- **Disabled while open:** seeding a **live scoped credential** into the box; running a
  **genuinely-untrusted / foreign remote voice** that holds anything sensitive.
- **Compensating controls:** trusted-code-only tasks on trusted hosts; the credential stays
  *out of the box* (a broker presents it to outbound requests — the model never sees the
  value).
- **Closure criterion:** `verify_b1()` confirms the full stack present + fail-closed at
  session seed (kernel floor: Landlock-net 6.7; else a real egress proxy / netns).
- **Ratchet guard:** `seed_live_credential()` / `admit_untrusted_remote()` refuse unless
  `verify_b1()` passes; `ocap-check` asserts no caller bypasses; the verifier is re-run per
  session (no COW-cloned-pod skip).
- **Seccomp egress floor — real, PROVEN, now DEFAULT on every live path (b1 slices 1a/1b/2).** A
  seccomp `socket()`-family deny kernel-denies TCP+UDP+DNS+raw egress for a confined child — the
  UDP/DNS/raw gap Landlock (TCP-only) leaves open — beneath the Landlock fs fence. Two prior gaps
  are now closed: (a) the deployment coupling — the guard rides IN the shipped `newt` via the hidden
  `newt __net-guard` self-exec (slice 1a), so `NetGrant::DenyAll` no longer needs a separately
  packaged helper; and (b) the primary attacker path — `run_command` routes through agent-bridle's
  ShellTool, whose spawn newt cannot filter, so the floor is installed AT the spawn owner: published
  **agent-bridle 0.7.15** adds `ChildNetworkPolicy::DenyDirect`, which installs the same seccomp deny
  on bridle's confining thread; `run_command` opts every shell engine into it (slice 2). The
  `ConstrainedExecutor` callers (build_check / crew) default to `NetGrant::DenyAll` (slice 1b). So
  every live attacker-exec path now denies direct egress by default, fail-closed. `verify_network_
  confinement()` reports this floor **Verified** (grounded by `net_guard_executor.rs` + the
  run_command socket-denial proof). The credential-bearing `b1` (`verify_b1`, still `Absent`) is
  UNCHANGED and STILL gates `seed_live_credential` / `admit_untrusted_remote` — it additionally
  requires the mediated-egress broker (#1599), which is deliberately deferred.
- **0.8.0 disposition:** does not block v0.8.0 — being closed on the still-unreleased **0.8.0** line
  (OCAP enforcement-floor epic #749). The dangerous capabilities it gates (`seed_live_credential`,
  `admit_untrusted_remote`) are fail-closed OFF while it is open; **basic egress is now fully denied**
  (TCP+UDP+DNS+raw via seccomp — #1599's socket-level goal met on Linux; the netns/egress-proxy form
  remains for the credential-bearing floor). Bounded confinement-hardening follow-ons, each tracked and
  NONE blocking v0.8.0: **#1599** (mediated egress proxy / netns for the credential floor). **#1600
  (SafeSubset/confined-shell env inheritance) is CLOSED** (step-8.9) for Newt's env-seam input:
  `venv_env_map` is an allowlist — `ConfinedCommand::env_clear` + a narrow name passthrough
  (default `HOME`/`USER`) + explicit `~/.newt/shell-env/` file imports — never an ambient copy; a
  regression test proves a parent-only secret (non-allowlisted name) never reaches that env seam.
  Windows #1633 separately grounds the actual `run_command` child path and exposes a shared
  agent-bridle `ShellTool` Windows spawn residual: the child process still inherits the parent's
  ambient environment, including provider-shaped secrets, before Newt can observe it. That was tracked
  under `windows-shelltool-env-inheritance` and is CLOSED by agent-bridle 0.8.0-rc.4; no Newt-local
  compatibility shim was ever installed.
  **#1601 (inherited-fd hygiene) is CLOSED** (step-8.8):
  `newt-net-guard` calls `close_inherited_fds()` (`close_range(3, ~0)`) before exec, so every
  attacker-influenced child has all fds ≥ 3 closed — an inherited fd (a capability that bypasses
  pathname confinement) cannot cross the fence (`net_guard_fd_hygiene.rs`: a control proves the fd is
  otherwise inherited; the guarded child cannot read it). Remaining follow-ons are bounded by `b1`'s OS
  sandbox as the eventual backstop.
- **Unreachable-guard-symbols:** `seed_live_credential`, `admit_untrusted_remote` — the two
  capabilities this entry gates. `ocap-check` proves (`check_state_proofs`) that neither is CALLED
  anywhere outside its defining file + tests, so a future contributor who wires either (e.g. a
  `pa login`) trips CI until `verify_b1` flips `Verified`.
- **Status:** GATED — this entry is scoped to the **CREDENTIAL-bearing** floor only: seeding a live
  scoped credential / admitting an untrusted remote. Both are UNREACHABLE (guard-symbols above,
  machine-checked), fail-closed (`require(verify_b1())` refuses; `verify_b1` is `Absent`), and
  forward-ratcheted (the OCAP-DANGER/GATE gate is required at every site). They need the deliberately
  deferred mediated-egress broker (#1599); CLOSES when it lands + `verify_b1` flips.
  **Scope note (do not over-read):** the DIRECT off-box socket floor (AF_INET/AF_INET6/AF_PACKET) is
  complete + Verified (`verify_network_confinement`), but that is NOT the same as complete network
  confinement — a confined child can still reach a host AF_UNIX deputy (pathname **and** abstract;
  Landlock does not govern unix-socket `connect`, proven by `af_unix_deputy.rs`). That INDIRECT-egress
  residual is REACHABLE and is tracked as its own **ACTIVE** deviation `local-deputy-egress` (below),
  closed by the same deferred netns/#1599. owner: — · review-by: #1599 / epic #749

### local-deputy-egress
- **Invariant (ideal):** a confined attacker-exec child cannot cause network egress by ANY path —
  neither a direct off-box socket NOR an indirect relay through an ambient local deputy (a host
  process reachable over local IPC that performs network on the child's behalf).
- **Practical caveat (now):** the ordinary DenyDirect floor enforces the DIRECT half by denying
  `socket(AF_INET/AF_INET6/AF_PACKET)`. The INDIRECT half is NOT enforced: the floor
  deliberately allows `AF_UNIX`, and Landlock's `AccessFs` rights include no unix-socket-connect
  right, so a confined child can `connect()` to ANY host AF_UNIX socket it can address — BOTH pathname
  (outside the fs fence) AND abstract-namespace. Proven by `af_unix_deputy.rs` (control: an
  out-of-fence file read is EACCES-denied while both socket forms CONNECT) and, on the run_command
  route, `run_command_child_can_reach_an_af_unix_abstract_deputy`. On Windows the analogous local
  deputy is a host named pipe whose DACL admits `ALL APPLICATION PACKAGES`: direct AppContainer
  loopback is denied, but `appcontainer_named_pipe_deputy`
  (`newt-core/tests/windows_appcontainer_adversarial.rs`) proves the child can send a payload to the
  pipe and cause the host deputy to relay over loopback. If a network-relaying local deputy is
  reachable (e.g. an exposed container-runtime socket or pipe), indirect egress is possible.
- **Build-only exception (#3297, #3314, #3320):** deny-all Linux builds attempt private user/network/mount
  namespaces before installing their fences. Success allows AF_INET/AF_INET6 within that namespace, initially
  containing only loopback, without a host interface or external route; AF_PACKET and io_uring stay
  denied. Host abstract Unix sockets are isolated too. Private tmpfs mounts hide host `/tmp` and
  `/dev/shm`; pathname Unix deputies outside those roots remain reachable. Host writes remain limited
  to their admitted roots, including the workspace and the owned build scratch run. The additional temporary read/write rules bind
  only handles opened on the private mounts after mounting, never host temporary roots. Limits are
  2 GiB/65,536 inodes for `/tmp` and 256 MiB/16,384 inodes for `/dev/shm`, charged to the build's
  existing memory cgroup rather than a namespace-specific budget. Their final namespace/mount
  references release the filesystems; Landlock prevents subsequent mounts. Environment paths stay
  unchanged. Before fork, a covered working directory, read/write root, PATH entry,
  tool home or temporary-directory value selects fallback, including symlinks into the
  covered roots. Missing inputs use their nearest existing ancestor; other resolution
  failures, `..`, and known account-lookup failures select fallback before setup.
  The exact, existing, canonical empty run directory acquired by the trusted caller
  is exempt as a grant root and temporary HOME/TMPDIR/TMP/TEMP/XDG_RUNTIME_DIR value
  (#3361). Its path is passed separately from child environment, never inferred by
  name. It is recreated empty with mode 0700 inside private temporary mounts; no
  host contents are copied. Ancestor, sibling and descendant grants, workspaces,
  PATH/GOPATH and tool-home inputs retain the covered-input rule. Prepared Build
  requests expose the stable scratch partition for approval, pre-push, ceilings
  and remembered grants, preserving exact lattice comparisons. Only after lease
  acquisition do argv execution and Brush dispatch project scratch-contributed
  roots to the owned run; independent input grants remain intact. This transient
  fence never replaces or enters stored approval authority.
  An operator override inside a covered mount follows this same rule; an override
  outside stays host-backed. Host scratch access is ownership and cleanup only:
  artifacts live in the workspace target, toolchains use held operator roots, Brush
  results use socketpairs, and the PID relay/init use a credentialed report socketpair, lifeline pipes and wait status.
  Fallback retains the host mount view and existing grants: an explicitly granted
  temporary write persists on the host; no new host write authority is added (#3337).
  The harness also verifies the system Git and its same-image exec-path alias in the host namespace
  (root-owned, unwritable ancestry on held descriptors) and binds that Git read-only over the alias
  in the build's mount namespace (#3318). A nested `git`-only fence then covers both names with its
  one rule for the granted object; the root-ownership rule is not relaxed inside the user namespace,
  and a different object at the alias stays refused. Fallback builds get no binding.
  A private devpts mount supplies at most 64 terminal pairs, with `/dev/ptmx` bound to its allocator.
  Post-mount handles grant read/write and, when the configured Landlock ABI handles it, IOCTL_DEV
  only within that instance. The default ABI 3 does not gate device ioctls; ABI 5 does. Builds can
  allocate their own terminals and use PTY allocation, window-size and termios ioctls. No host
  terminal path is granted. Seccomp denies TIOCSTI and TIOCLINUX; terminal stdio is refused before
  exec, and the descriptor guard closes ambient inherited terminals and sockets in either mode.
  The devpts limit is per instance, also subject to the kernel's global PTY pool; it does not
  reserve 64 pairs or impose an aggregate budget across builds. Failed namespace/mount setup
  retries in a fresh child with the original DenyDirect floor and its existing IPC limitations.
  This narrows the build route's abstract-socket surface; it does not close this deviation.
  The Brush worker's stdout and stderr are one-way socketpairs on Linux and macOS
  (#3321), which cannot be opened again by pathname. The host only drains output;
  this channel provides no I/O service. Framing, bounded stderr diagnostics and
  supervisor lifetime are unchanged. The private-build stdio check already permits
  these AF_UNIX sockets while refusing terminals and other socket families.
  Every Linux private build (argv or Brush) gets a private PID namespace
  ([`../design/private-pid-namespace.md`](../design/private-pid-namespace.md), #3321).
  Its payload is PID 2 and cannot name host processes through PID syscalls.
  A PID or procfs setup failure takes the fresh-child deny-all fallback; the
  diagnostic names host process IDs as still visible and signalable.
  Creation-time pidfds arrive over a harness-created report socketpair;
  only the never-exec'd relay sends, before restricting itself. Init and payload close
  its sender immediately after creation. The receiver requires one complete message,
  exactly two pidfds, kernel credentials matching the relay and operator uid/gid, and
  EOF; every exposed live PID/namespace-role fact must match. **Residual:** after reap,
  fdinfo loses the PID and namespace coordinates. Such a handle's role is attested by
  channel provenance and kernel sender credentials, not per-descriptor metadata;
  a trusted-creator defect substituting another reaped pidfd is not detectable there.
  Timeout/cancellation/drop wait at most 500 ms for init's pidfd to become readable.
  Expiry reports incomplete teardown: an uninterruptible syscall may outlast the bound.
  No process is reopened by its reported number, and no payload exec gate is added.
  The worker hello now carries kernel credentials. Before sending authority, the
  harness verifies the sender's uid, executable, namespace translation and, for
  private workers, relay parentage and the live creation-time payload pidfd.
  Brush binds its broker to this authenticated host coordinate. Inside a private
  namespace, an outside launcher is accepted only when both parent/peer PIDs and
  the frame's kernel sender PID are zero with the same uid and stable snapshots;
  its image cannot be named there. Flat launcher image checks remain in place.
  Broker transport now translates the kernel sender's PID and accepts an
  ancestor's zero coordinate only inside a non-initial PID namespace, retaining
  the same-uid check. Native spawn registration transfers a pidfd, checks its
  host parent/image and namespace translation, and retains it through the
  session. A bootstrap-bound private worker's non-dumpable relay image is not
  reopened; its parent/birth and own image/birth are checked on both snapshots.
  Flat worker and helper image checks remain. Linux rights receipt skips raw
  credential bytes in fdguard, avoiding rustix's nonzero-only PID representation
  without changing SO_PASSCRED. No new authority or wire identity is introduced.
  The real native commit is exercised in private and forced-fallback modes.
  The private payload mounts read-only `subset=pid` procfs
  and grants reads against that new object. Host processes and global proc files
  are absent; init's environment remains denied and its inherited command line
  is zeroed. Setup failure selects the same deny-all fallback. **Residual:** own
  per-process mount/cgroup files disclose host mount and cgroup information;
  same-build siblings can inspect one another, and init's stat/status/statm
  disclose the harness's memory footprint. Syscalls still expose boot time,
  resource totals and hostname. The worker's spent nonce remains readable in its
  environment; its result sockets cannot be reopened by pathname. This stage
  does not enable the switch on any additional production route.
- **Residual:** 🟠 REACHABLE — the public claim must name the direct mechanism (socket-family
  denial or private-loopback isolation), NOT "hostile code cannot exfiltrate over the network".
- **Disabled while open:** nothing — this is a confinement LIMITATION on the always-reachable
  `run_command` / build_check / crew paths, not a gated capability: there is no fail-closed toggle
  (the child runs with the incomplete confinement). It is therefore honestly **ACTIVE**, not
  GATED/BOUNDED — reachable, and not bounded by any CLOSED invariant (the fs fence does not govern
  socket connect, so it cannot bound which deputies the child reaches).
- **Compensating controls:** the DIRECT-egress floor stands (no self-opened off-box socket); the
  child is fs- and exec-fenced, limiting what it can DO with a deputy but not stopping it reaching
  one; a hardened host removes ambient network-relaying deputies (not a hard guarantee). FD-hygiene
  note (agent-bridle 0.8+): the run_command route's safe-subset spawner now closes ambient
  descriptors before exec (`agent-bridle-fdguard`'s `deny_inherited_fds`,
  `CLOSE_RANGE_CLOEXEC`-based), the same guarantee the DenyAll `newt-net-guard` route's explicit
  `close_range(3,~0)` gives (`run_command_route_fd_hygiene_is_cloexec_based_via_fdguard`) — a
  non-CLOEXEC network fd is now closed on both routes, not just inherited-and-CLOEXEC'd. The
  asymmetry this note previously recorded is closed as of the 0.8.0-rc.4 upgrade.
- **Closure criterion:** a network namespace (unprivileged netns — blocked by host policy on Ubuntu
  ≥ 23.10) or an equivalent that isolates BOTH the abstract unix namespace AND pathname reachability
  — the mediated-egress / netns floor of #1599 — plus the Windows named-pipe/local-IPC deputy
  surface, making the only egress an explicit broker capability.
- **Ratchet guard:** `af_unix_deputy.rs` and `appcontainer_named_pipe_deputy` PIN the current
  reachability, so a future fence that closes either platform's local-deputy path trips CI and
  forces this entry + the `verify_network_confinement` claim to widen honestly.
- **Platform scope (macOS — #1632):** `macos: DENIED`. Unlike Linux (seccomp allows AF_UNIX,
  Landlock does not govern unix-socket connect), macOS Seatbelt's `(deny network*)` governs the
  AF_UNIX `connect` **itself**, so a confined child cannot reach a pathname host deputy at all —
  a STRONGER guarantee than the fs fence alone. Proven on real `sandbox-exec` by
  `macos_seatbelt_adversarial::seatbelt_pathname_af_unix_deputy` (macOS 26.5.2). This does NOT
  close the entry: the **Linux** residual is unfixed, so the overall status stays OPEN. See
  `docs/security/platform/macos-evidence.md`.
- **Status:** OPEN — reachable + unbounded ON LINUX AND WINDOWS; the netns / mediated-egress floor
  (#1599) closes the Linux half, while Windows requires an equivalent local-IPC boundary. This is a
  genuine ACTIVE deviation on Linux and Windows; on macOS it is DENIED (above). A macOS result must
  not cosmetically close either residual. owner: — · review-by: #1599 / epic #749.

### mach-xpc-ambient-deputy
- **Invariant (ideal):** a confined child reaches NO ambient host service (Mach/XPC) that could act
  as a filesystem or network deputy on its behalf — the macOS analog of `local-deputy-egress`.
- **Practical caveat, NARROWED (newt-agent#2673, agent-bridle#406+#405, ADR 0015 amendments E5/E6,
  vendored 2026-10-01):** for a `net_direct_denied` shape — `net: none` (deny-all, what
  `workspace_confined_caveats`/`build_tool_request` use today), `unix:`-only, `mach:`-only, or a
  mixture of only those — the generated Seatbelt SBPL profile now installs a **zero** Mach-lookup
  floor: `(deny mach-lookup)` with NO ambient re-allow (the old ambient compatibility list is gone;
  a named service is reachable only via an explicit `mach:<service>` grant, which is denied in a
  `build_tool_request`/`run_command` call since none is ever granted today). Closed by agent-bridle's
  own native evidence (not re-derived here): unix-domain sockets, `open(1)`/LaunchServices, Darwin
  notifications, pasteboard, `iokit-open`, `sysctl-write`, a write-class `file-ioctl`,
  `process-info`/`signal`, XPC beyond `mach-lookup`, and AppleEvents are each shown closed or
  correctly placed out of the net-egress threat model (full table: agent-bridle
  `docs/adr/0015-macos-seatbelt-net-loopback-and-remote-host-frontier.md` amendment E6 and
  `docs/security/platform/macos-evidence.md`). **For every OTHER net shape — a loopback allowlist, or
  any caveat carrying a real host grant — NOTHING CHANGED**: no Mach floor is installed at all
  (`seatbelt_profile_with`'s net branch only touches mach-lookup for the direct-denied family), so
  Mach service lookup stays fully AMBIENT there, same as before this backport.
- **Residual:** 🟡 NARROWED (macOS, deny-all/`unix:`/`mach:`-only net) — ungranted named Mach/XPC
  lookups are closed by the zero floor, backed by agent-bridle's native evidence; an
  operator-granted `mach:<service>` class remains reachable by design (reported L4 Advisory, not a
  Kernel-closed claim — agent-bridle#416 round-2 review). 🟠 STILL REACHABLE (macOS, loopback or
  host-granted net) — bounded in practice by what ambient XPC services exist on the host, not by any
  Newt-enforced kernel rule; unchanged.
- **Disabled while open:** nothing — a Seatbelt confinement LIMITATION on the loopback/host-granted
  `run_command` / build_check / crew paths, not a gated capability (no fail-closed toggle; the child
  runs with the incomplete confinement for those shapes). The deny-all shape used by
  `build_tool_request`/`workspace_confined_caveats` today is no longer in this category.
- **Compensating controls (for the still-reachable shapes):** the fs, exec, and direct-egress
  (`(deny network*)`) fences all stand, limiting what the child can DO with a deputy; a hardened host
  removes unnecessary ambient XPC services (not a hard guarantee); Newt tasks are
  trusted-code-on-trusted-host today.
- **Closure criterion (remaining residual, loopback/host-grant shapes):** the same zero-floor
  mechanism extended to those shapes — which agent-bridle's own ADR explicitly does NOT claim (SBPL
  cannot express a general host allowlist at all, and a loopback grant installs no Mach floor because
  it has nothing to re-deny against) — or a separate mechanism altogether. Not expected soon; no
  owner assigned.
- **Ratchet guard:** two halves, because only agent-bridle's spawn funnel renders the profile.
  agent-bridle's `net_none_profile_installs_the_zero_mach_floor` pins the zero floor
  (`(deny mach-lookup)`, no `(allow mach-lookup`) for the `net: none` shape, and
  `macos_seatbelt_adversarial::seatbelt_mach_xpc_deputy_surface` pins that
  `workspace_confined_caveats` is that shape. A change that removes the floor, re-allows a service
  ambiently, or widens the fence trips one of them and forces this entry to be re-derived.
- **Status:** OPEN — macOS: ungranted named Mach/XPC lookups denied for deny-all/`unix:`/`mach:`-only
  net; an explicitly granted deputy class remains reachable, reported L4 Advisory, not Kernel-closed
  (agent-bridle#416 round-2 review corrected the earlier "DENIED, not reachable" framing of the whole
  `unix:`/`mach:` family — a granted class was always reachable by design). Loopback/host-granted net
  unaffected: no Mach floor installed at all. Linux and Windows builds are unaffected (no Mach).
  Originally discovered by #1632; narrowed by #2673; reworded by agent-bridle#416 round 2. owner: —
  · review-by: #1599 / epic #749.
- **Scope correction (newt-agent#2673 follow-up, agent-bridle#417, 2026-10-02):** the `net: none`
  zero-floor promotion described above only ever applied to callers whose spawn declared the
  AUDITED stdio shape (`ConfinedStdio::Piped`/`Null`) — `ConstrainedExecutor`
  (`build_tool_request`/`workspace_confined_caveats`). The Brush engine's own trusted-worker spawn
  (`run_command` under `ShellEngine::Brush`, `agent_bridle::BrushShellTool`) used a raw, unaudited
  stdin (its one-shot control socket) and so could not reach THIS entry's zero-floor promotion at
  all — it refused admission outright under any restricted net scope, including `net: none`, before
  the Mach-deputy question was even reached. agent-bridle#417 (ADR 0015 amendment E7, backported in
  this same commit) adds a named, audited `ConfinedStdio::WorkerControl` variant for that channel, so
  `run_command`-via-Brush now ALSO reaches this entry's `net: none` zero-floor promotion — closing a
  gap this entry did not previously name. Does not change this entry's residual (loopback/host-grant
  net is still unaffected on either route); does not change its Status.
  The worker's output channels now use sealed `ConfinedStdio::WorkerOutput` handles
  (#3321): fresh socketpairs with the host's write direction and the child's read
  direction shut down. Only the worker spawn can mint these handles; arbitrary
  `Other` stdio remains unaudited. The output channel has no host request protocol.

### windows-inheritable-handle-leak
- **Invariant (ideal):** an attacker-exec child receives only explicitly granted capabilities; arbitrary
  inheritable OS object handles already open in the Newt parent cannot cross the AppContainer launcher
  chain and remain usable inside the child.
- **Practical caveat (now):** Windows AppContainer confines path and network reach, but the current
  shared spawn proof does not establish that every inheritable parent handle is stripped before the
  AppContainer child starts. The real Windows proof `appcontainer_inheritable_handle_inheritance`
  (`newt-core/tests/windows_appcontainer_adversarial.rs`) deliberately creates an inheritable file
  handle in the parent, launches a PowerShell child through `ConstrainedExecutor`/AppContainer, and
  records whether the child can write through that raw handle value. The local Windows host produced
  `HANDLE-LEAK`; GitHub-hosted runner behavior may close this specific raw handle. Because one
  supported Windows host/launcher chain produced usable ambient object authority, this row remains
  ACTIVE until the shared spawn path proves arbitrary inheritable handles are blocked everywhere.
- **Residual:** ACTIVE (Windows) - host-sensitive but real. A path policy can deny opening a file while
  a pre-opened inheritable handle still grants access to that object on at least one supported Windows
  host.
- **Disabled while open:** nothing — this is a confinement limitation on attacker-exec children, not a
  gated feature. The child runs; the residual is bounded only by the discipline of not creating
  inheritable sensitive handles before the spawn.
- **Compensating controls:** most ordinary Rust/std handles are non-inheritable or CLOEXEC-equivalent
  by default; Newt does not intentionally grant sensitive inheritable handles to attacker-exec
  children. That is not a hard guarantee, so the row remains ACTIVE until the spawn path explicitly
  clears or constrains handle inheritance.
- **Closure criterion:** the Windows spawn path must prevent arbitrary inherited handles from crossing
  into AppContainer children, either by using a handle allow-list (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`
  / `STARTUPINFOEX`) or by setting `bInheritHandles = false` through the launcher chain, with a
  positive control proving an intentionally allowed stdio/pipe handle still works when needed.
- **Ratchet guard:** `appcontainer_inheritable_handle_inheritance` always proves the child actually ran
  under AppContainer and records the observed inheritable-handle classification. When the shared fix
  lands, flip the test to require the marker write to fail on all Windows runners and keep a positive
  control for explicitly allowed handles.
- **Status:** OPEN — Windows-only ACTIVE residual; owner: — · review-by: Windows AppContainer handle
  hygiene follow-up.

### windows-appcontainer-exec-allowlist
- **Invariant (ideal):** an operator's exec allowlist (`exec = { only = ["git", "cargo"] }`) confines
  a child to those programs on every platform.
- **Practical caveat (now):** agent-bridle 0.8's L3 admission projects what the backend actually
  installs. AppContainer bounds exec only with the deny-all child-process block, so a non-empty
  allowlist resolves to `Unknown` on the Exec axis (`AppContainerSandbox::resolved_authority`) and
  `admit` refuses the spawn. Enforcing an allowlist there is an Interceptor's job, not the container's.
- **Residual:** 🟡 FAIL-CLOSED (Windows). No authority leaks. Instead, every allowlisted
  `newt-mcp-server` `shell_run` on Windows is refused in-band with
  `backend authority on the Exec axis is not decidable … (L3 BOUND)`. Linux and macOS are unaffected.
- **Disabled while open:** allowlisted `newt-mcp-server` `shell_run` on Windows (refused, not gated).
- **Compensating controls:** the refusal happens before spawn; nothing runs unconfined.
- **Closure criterion:** an agent-bridle release that can admit an exec allowlist under AppContainer,
  for example one bounded by an Interceptor. Flip the pin below back to a success test then.
- **Ratchet guard:** `shell_run_exec_allowlist_is_refused_on_windows`
  (`newt-mcp-server/src/handlers.rs`) pins the refusal.
- **Status:** OPEN — accepted on the agent-bridle 0.8 bump (#2596).

### windows-shelltool-env-inheritance
- **Invariant (ideal):** every confined `run_command` child on Windows starts from an explicit
  environment allow-list: Newt's structured env seam plus any operator-granted shell env imports, never
  an ambient copy of the Newt parent process. Provider credentials such as `OPENAI_API_KEY` and
  `OPENAI_BASE_URL` must not cross unless explicitly granted for that child.
- **Practical caveat (now):** the actual Windows `run_command` route is
  `dispatch_bridled_shell` -> agent-bridle `ShellTool` -> `agent-bridle-aclaunch.exe`. In published
  agent-bridle 0.7.15, `agent-bridle-tool-shell` clears the ambient child env only under the Unix
  implementation; the Windows child env contract was inherited. agent-bridle 0.8.0-rc.4 closes it:
  the route-level proof `run_command_windows_provider_env_is_not_inherited`
  (`newt-core/src/agentic/tools_tests/helper_windows_appcontainer.rs`) launches through the real
  AppContainer backend and proves a parent-only `OPENAI_API_KEY` does NOT reach the child (the
  child prints `EMPTY`). The separate `ConstrainedExecutor` seam does not have
  this leak: `appcontainer_child_does_not_inherit_provider_credentials`
  (`newt-core/tests/windows_appcontainer_adversarial.rs`) proves only explicitly granted env crosses
  there.
- **Residual:** ✅ CLOSED for the leak (agent-bridle 0.8.0-rc.4). Not yet proven on this route:
  that an explicitly granted env var still reaches a Windows ShellTool child.
- **Disabled while open:** nothing automatic — this is a shared spawn-abstraction defect on an
  always-reachable attacker-exec route, not a gated capability. Operators who run Newt with live
  provider credentials should treat Windows `run_command` env isolation as unproven until the shared
  fix lands.
- **Compensating controls:** the AppContainer fs/net boundary still holds; this residual is env
  authority only. ConstrainedExecutor callers already strip ambient env. The correct fix belongs in
  agent-bridle's Windows ShellTool spawn path (or a shared ShellTool env policy), not in a Newt-local
  Windows wrapper around bridle.
- **Closure criterion:** consume an agent-bridle release whose Windows ShellTool starts from an empty
  or explicitly minimal environment, with a real Windows regression test proving a parent-only
  provider credential is absent while explicitly granted env still appears. Tracked upstream as
  Gilamonster-Foundation/agent-bridle#323.
- **Ratchet guard:** `run_command_windows_provider_env_is_not_inherited` requires `EMPTY` (flipped
  from the former `..._inheritance_is_active` leak pin on the 0.8 bump).
- **Status:** CLOSED — agent-bridle#323, consumed via agent-bridle 0.8.0-rc.4.

### unconfined-fallback-on-missing-backend
- **Invariant (ideal):** an attacker-exec route must, on EVERY supported platform, either enforce the
  requested fs/net authority with a real OS boundary OR REFUSE before hostile code runs — never
  silently fall back to advisory (host) execution because the native backend is unavailable.
- **Practical caveat (now):** the `ConstrainedExecutor` callers (build_check / crew) mint under a
  Kernel strength floor, so a missing fs/net backend REFUSES (`confinement_unenforceable`). The
  `run_command` route (`dispatch_bridled_shell`) dispatches at the DEFAULT (Advisory) floor. Where the
  native fs/net backend is present (Linux+Landlock, macOS+Seatbelt, Windows+AppContainer) the fence is
  kernel-enforced and this is confined. Windows feature-path update (#1633): with
  `windows-appcontainer` compiled in, hiding `agent-bridle-aclaunch.exe` from PATH now refuses before
  the hostile command runs (`run_command_windows_missing_launcher_refuses_not_host_fallback` and
  `appcontainer_missing_backend_refuses_not_host`). But where a RESTRICTED fs/net axis has NO backend
  at runtime or in the compiled feature set (old Linux w/o Landlock; `sandbox-exec` missing on macOS;
  Windows builds without the AppContainer backend), run_command can still collapse to ADVISORY — a
  compiled hostile child runs on the host (only the in-process L2 interceptor gates the brush engine's
  own exec decisions). A blanket Kernel floor is the WRONG fix: run_command legitimately restricts `exec`,
  which Landlock enforces only as `interceptor` (the `exec-behavior-bound` BOUNDED residual), so a
  blanket Kernel floor refuses every exec-restricted command even on Landlock (empirically verified in
  this pass).
- **Residual:** 🟠 REACHABLE on platforms/builds where the native fs/net backend is unavailable or not
  compiled in. The Windows `windows-appcontainer` feature path has a missing-launcher refusal proof,
  but that does not close the cross-platform/per-axis floor debt.
- **Disabled while open:** nothing — a confinement LIMITATION on the always-reachable run_command
  route, not a gated capability.
- **Compensating controls:** on the SUPPORTED platforms with the backend present (the normative case)
  run_command IS kernel-confined; Windows #1633 additionally proves missing-launcher refusal for the
  AppContainer feature path. The only documented unconfined route is the operator
  `--disable-ocap` / `--full-access` path, which is operator-frozen (`noninteractive-launch-policy`),
  never repo/model selectable.
- **Closure criterion:** a PER-AXIS strength floor at the agent-bridle boundary (fs/net = Kernel,
  exec = Interceptor-OK) so run_command REFUSES when the fs/net fence cannot be kernel-enforced while
  still tolerating the interceptor-level exec residual. Fix at the shared bridle boundary + consume a
  bugfix release; do NOT add newt-local duplicate sandbox logic.
- **Ratchet guard:** to land with the fix — a real-resource test that forces `backends.disable =
  ["landlock"]` (an available-but-disabled native backend) and asserts run_command REFUSES rather than
  running advisory.
- **Status:** OPEN — reachable on any config where the native fs/net backend is unavailable; the
  per-axis bridle floor closes it. owner: — · review-by: agent-bridle per-axis strength floor.

### disclosure-gate-live-path
- **Invariant (ideal):** *every* tool result passes a single disclosure filter before it is
  pushed into `messages` (one chokepoint at `mod.rs:1312`/`2025`).
- **Practical caveat (now):** **step-6.1a** wired the by-VALUE `ocap::DisclosureFilter` into the
  SINGLE live tool-result chokepoint — `maybe_offload_tool_result` (`agentic/mod.rs`), which all four
  backend loops call and nothing else to make a `{"role":"tool"}` content string, including the
  early-return tools (`run_command`/`lifecycle`/`prompt_read`/`artifact_read`) the offload/spill
  redaction never touched. Threaded via a new `ChatCtx.disclosure` (`None` = inert, bit-for-bit
  unchanged). **step-6.5 LANDED session-start registration + the summary path:** both live ChatCtx
  builders — the headless driver (`agentic/driver.rs`) and the interactive TUI (`newt-tui/chat.rs`) —
  now build a session filter via `ocap::session_disclosure_filter(api_key)` (registers the live
  provider bearer value; inert when absent) and pass `Some(&filter)`, so the tool-result chokepoint
  is LIVE; and the three backend loops' `final_summary_*` outputs are value-filtered through
  `redact_model_facing` before they leave the loop. Remaining gaps: (i) the next-turn
  **observation/compaction** memory still redacts shape-only (`redact_secrets`, 7 regexes), not by
  value; (ii) **streaming/chunked** deltas printed live and non-`api_key` secrets (MCP credential
  handles, brokered/temporary tokens) are not yet registered; (iii) `ChatCtx.disclosure` is still an
  `Option` — a *future* builder could pass `None` (the "no alternate path" guarantee wants the field
  made required).
- **Residual:** 🟢 closed. **step-6.6** routed the last funnels through the registered-secret value
  filter: the observation / compaction / spill memory path (`redact_secrets` now also applies the
  by-value filter) and, via a `scoped_session_disclosure` TLS backstop installed per driven turn, the
  tool-result chokepoint and the summary path too — so even a caller that forgot the explicit
  `&DisclosureFilter` param cannot place tool-derived text into model context unfiltered. Streaming /
  error deltas are covered transitively: with every INGRESS funnel filtered the model never RECEIVES
  a registered secret, so it cannot echo one into its streamed output (the summary path filters the
  final answer regardless). The one remaining risk — a FUTURE model-ingress path added without
  routing through a funnel — is a fresh-audit obligation, not a known open hole; it is the standing
  job of the convergence audit + would be caught by the guards below going stale.
- **Disabled while open:** seeding **any secret-bearing file the worker can `read_file`/
  `cat`** (until registration + convergence land).
- **Compensating controls:** keep secrets out of the box; the value-filter chokepoint (step-6.1a) is
  ready to redact by known value the moment B3 registers it — no longer only shape-matching.
  **step-6.2** hardened the by-value primitive itself to the full re-encoding matrix — base64
  (standard + url-safe, padded + unpadded), hex (lower + upper), percent/URL-encoding, the `\xXX` /
  `\uXXXX` string escapes, and **chunk-split** obfuscation (whitespace normalisation) — with `redact`
  now fail-closed (a split form that can't be excised inline withholds the whole text). So the moment
  registration lands, the live chokepoint catches every common exfil transform, not just raw/base64/
  hex.
- **Closure criterion:** all three disclosure paths share one **value** chokepoint; the session
  secret is registered at start; a canary seeded at session start never appears in the model-facing
  message stream in any encoding.
- **Ratchet guard:** `disclosure_chokepoint_redacts_registered_canary_in_every_encoding` (`agentic/mod.rs`,
  step-6.1a) — a registered canary embedded raw + base64 + hex in a tool result is absent from the
  chokepoint output in every encoding (`DisclosureFilter::leaks == false`), and the `None` path is
  byte-identical. The primitive's own matrix is guarded by `catches_base64url_reencoding`,
  `catches_base64_nopad_reencoding`, `catches_uppercase_hex`, `catches_percent_encoding`,
  `catches_string_escapes`, `catches_chunk_split_raw`, `catches_chunk_split_base64`,
  `redact_withholds_chunk_split`, and `redact_post_condition_holds_for_every_form` (`ocap_tests/disclosure.rs`,
  step-6.2). **step-6.5:** `session_filter_registers_a_real_provider_key` +
  `session_filter_ignores_trivial_or_absent_key` (`ocap_tests/disclosure.rs`) prove the live registration; the summary
  redaction is `redact_model_facing` at the three `final_summary_*` returns (`agentic/mod.rs`).
- **Status:** CLOSED — step-6.6. `verify_disclosure_gate()` now returns `Verified`: the session
  secret is registered at start (`session_disclosure_filter`, both live builders) and value-filtered
  at every model-ingress funnel (tool-result chokepoint, summary, memory/observation/compaction/spill)
  via the explicit param + the TLS backstop, proven by
  `no_model_ingress_funnel_leaks_a_registered_session_secret`,
  `redact_secrets_value_filters_a_registered_session_secret`,
  `session_tls_redacts_installed_secret_and_restores`, and the step-6.1a/6.2 chokepoint + matrix
  guards. Note: flipping this does NOT enable `seed_live_credential` — that still requires
  `verify_b1` (Absent). · owner: — · review-by: the convergence audit re-verifies no new bypass path.

### sod-proposer-not-worker
- **Invariant (ideal):** the policy-proposing surface is cryptographically a *different,
  more-trusted* identity than the confined worker; observe-then-propose is taint-aware.
- **Practical caveat (now):** `role` is a descriptive string; observe-then-propose would
  ingest the worker's own transcript as ground truth → the worker authors its own ceiling.
- **Residual:** 🟠 high — privilege escalation by self-proposal.
- **Disabled while open:** **auto-apply** of any proposed policy (every promotion requires a
  human approval bound to the lowered-Caveats hash) and observe-then-propose over a
  *credentialed* transcript.
- **Compensating controls:** human-in-the-loop approval (no auto-apply); meet-to-ceiling caps
  absolute authority regardless of proposal.
- **Closure criterion:** a distinct proposer key (`proposer_fp ≠ worker_fp`, verified) +
  taint-aware proposal that down-weights worker-controlled transcript.
- **Ratchet guard:** the promote path refuses if `proposer_fp == worker_fp`; `ocap-check`
  asserts no auto-apply path exists.
- **Unreachable-guard-symbols:** `auto_apply_policy` — `ocap-check` (`check_state_proofs`) proves it
  has no caller outside its defining file + tests, so wiring an auto-apply flow trips CI.
- **0.8.0 disposition:** DOES NOT block v0.8.0 — **follow-on**. `auto_apply_policy` is fail-closed
  OFF while this is open (every promotion needs a human approval bound to the lowered-`Caveats`
  hash), so no self-proposal privilege escalation is reachable; the distinctness half is already
  checkable. Not in the hostile-repo/model live-turn path. Tracked: this register entry (CI-gated).
- **Status:** GATED — the capability this gates (**auto-apply of a worker-proposed policy**) is
  **UNREACHABLE**: there is no swarm worker-proposal flow — proposal is operator-only, so
  `proposer == worker` never arises with a *distinct* worker to separate, and `auto_apply_policy`
  has no caller (grep-verifiable). It is **fail-closed** (every promotion requires a human approval
  bound to the lowered-`Caveats` hash; the promote path refuses `proposer_fp == worker_fp`) and the
  forward obligation is **machine-enforced** (`ocap-check` asserts no auto-apply path exists). Do
  NOT stand up a worker-proposal architecture merely to demonstrate SoD for a feature that does not
  exist; CLOSES if/when a distinct-proposer swarm flow is actually built. owner: — · review-by: when
  a worker-proposal flow is designed.

### fs-canonical-containment
- **Invariant (ideal):** file dispatch opens only objects beneath the granted authority,
  including during root acquisition; a pathname check alone is not a filesystem boundary.
- **Practical caveat (now):** `tui_permits_path` checks lexical containment. On macOS,
  a fixed table authenticates root-owned `/tmp`, `/var`, `/etc` links to their expected
  `/private` targets once at process startup (or first use by library embedders). An
  unexpected link disables that mapping. Grant recording and request matching only
  substitute those fixed prefixes; stored roots are never dynamically canonicalized.
  Linux and Windows retain their prior lexical matching and relative-scope behavior.
- **Residual:** pathname grants and signatures do not pin an inode. Replacing a root
  with a different real directory is not detected. Linux root acquisition still follows
  ambient symlinks; Windows retains its existing fallback. Subprocess launchers have
  separate root-acquisition rules; the file-tool tests below do not prove Brush execution.
- **Disabled while open:** seeding a shared filesystem across mutually-distrusting voices
  where one can replace the other's roots; relying on pathname grants alone for a
  genuinely-untrusted worker.
- **Compensating controls:** Linux file tools use `WorkspaceDir` with beneath-fd
  `openat2` resolution after acquiring a root. On macOS, root acquisition and subsequent
  file operations walk components through held descriptors with `O_NOFOLLOW`, rejecting
  both mutable root and ancestor symlinks, including swaps after lexical admission.
  Durable legacy entries gain only the authenticated system-alias equivalence, preserving
  deny/passkey/ask precedence and read-only approvals. Mutable legacy alias strings cannot
  authorize their current targets; macOS file dispatch refuses those aliases. Reapprove
  the intended non-symlink path; signatures alone cannot recover the prior intended object.
- **Closure criterion:** every platform and caller must acquire authority from an already
  held root/parent and perform operations beneath that object, with adversarial tests for
  root replacement and missing components. The macOS alias compatibility and no-follow
  acquisition close the symlink witnesses for file dispatch, not every caller's residual.
- **Ratchet guard:** `newt-core/tests/fs_cap_object_bound.rs` (step-52.1, real-fs tier) drives
  real `..`, absolute, in-tree-relative-symlink-escape, and absolute-symlink-escape paths through
  `WorkspaceDir` and asserts denial, with an explicit contrast test proving the object resolver
  denies exactly what a lexical `starts_with` admits — neutering the resolve flags fails 5 of the
  8 (verified red→green). `read_file_symlink_under_workspace_escaping_is_denied` (`newt-core/src/agentic/tools_tests/execute_filesystem.rs`,
  step-52.2, real-fs tier) drives a confined `read_file` over a symlink-escape path and asserts the
  read is *denied* rather than exfiltrating the outside file (fails on the pre-rewire arm — verified
  red→green). `list_dir_symlink_under_workspace_escaping_is_denied` (`newt-core/src/agentic/tools_tests/execute_filesystem.rs`, step-52.3, real-fs
  tier) + `read_dir_lists_contained_entries` / `read_dir_denies_a_symlink_escape_directory`
  (`fs_cap_object_bound.rs`) drive a confined `list_dir` (and the underlying `WorkspaceDir::read_dir`)
  over a symlink-escape directory and assert it is *denied* rather than enumerated (verified
  red→green — neutering the resolve flags re-fails them). `write_file`'s escape residual is now
  proven closed by `physical_symlink_escape_write_is_denied_object_bound` (`newt-core/src/agentic/tools_tests/execute_file_artifacts.rs`, step-52.4) —
  the *flip* of the old `..._mutates_under_existing_policy...` test: a confined `write_file` through a
  symlink-escape path is denied and the outside file is left unchanged (verified red→green) — plus
  `create_dir_all_makes_nested_dirs_beneath` / `create_dir_all_denies_a_symlink_escape_component`
  (`fs_cap_object_bound.rs`) ground the object-bound `mkdir -p`. `edit_file_symlink_under_workspace_escaping_is_denied`
  (`newt-core/src/agentic/tools_tests/execute_filesystem.rs`, step-52.5) proves BOTH the read of `existing` (which could leak an outside file's head
  on a no-match) and the write are object-bound beneath the `fs_write` root — the escape is denied and
  the outside file is left unchanged (verified red→green). `delete_file_symlink_under_workspace_escaping_is_denied`
  (`newt-core/src/agentic/tools_tests/execute_filesystem.rs`, step-52.6) proves the removal is object-bound via `unlinkat` on the resolved parent — a
  symlink-escape delete is denied and the outside file survives (before the rewire `remove_file`
  followed the intermediate symlink and deleted outside); `unlink_removes_a_contained_file` /
  `unlink_denies_a_symlink_escape_parent` (`fs_cap_object_bound.rs`) ground the primitive. `find`'s
  recursive-read root is now object-bound to the workspace (replacing its canonicalize-`starts_with`
  TOCTOU; `find_refuses_root_outside_workspace` + `find_does_not_follow_symlinks_out_of_workspace`
  (`newt-core/src/agentic/tools_tests/execute_find.rs`) pin it). The `newt-tools` applier primitives (`apply_whole_files` / `fuzzy` / `diffy`) read AND
  write object-bound through one shared owner (`read_contained_opt` / `write_contained` +
  `WorkspaceDir::rename`), proven by `apply_whole_files_denies_symlink_escape_object_bound`
  (step-52.7). `tui_permits_path` is now documented as a lexical *pre-filter* (renamed
  `tui_permits_path_is_a_lexical_prefilter_not_the_fence`) — the object-bound arms are the fence.
- **Status:** CLOSED for below-held-root resolution on Linux (step-52.7): file arms and
  write primitives use `WorkspaceDir` (`openat2 RESOLVE_BENEATH`). This classification covers
  escapes below an already acquired descriptor, NOT ambient acquisition of that descriptor;
  Linux root replacement remains a residual as described above. macOS now refuses root and
  ancestor symlink replacement during acquisition as well. **macOS (#2294):** `fs_cap` is
  `#[cfg(any(target_os = "linux", target_os = "macos"))]`; its macOS arm is "a descriptor-relative
  `openat` walk with `O_NOFOLLOW` for every component", and `newt-core`'s read, write, list,
  delete, and directory-traversal arms resolve through it. **Residual (macOS):** two consumers are
  still `#[cfg(target_os = "linux")]`. (a) `find_root_contained` (`newt-core/src/agentic/tools.rs`)
  keeps a canonicalize-and-prefix check that admits the root when canonicalize fails:

  ```rust
  #[cfg(not(target_os = "linux"))]
  fn find_root_contained(/* … */) -> bool {
      match (
          std::path::Path::new(workspace).canonicalize(),
          full.canonicalize(),
      ) {
          (Ok(ws), Ok(root)) => root.starts_with(&ws),
          // Can't canonicalize — keep the old permissive behaviour (deny only on a
          // proven escape).
          _ => true,
      }
  }
  ```

  Smart mode refuses native `find` on every platform, so only non-smart sessions reach it.
  (b) The `newt-tools` applier's `write_contained` / `read_contained_opt`
  (`newt-tools/src/patch.rs`), which back `apply_whole_files` / `apply_patch` for the coder and
  ACP worker, use `std::fs` (see `acp-worker-fs-scope`). Other non-Linux platforms keep the
  lexical `std::fs` path. **Documented divergence, not a containment gap:** on macOS an
  `edit_file` / `write_file` to an in-tree symlink is denied as `fs_write` (the conservative walk
  refuses every link), whereas Linux follows it under `RESOLVE_BENEATH` (measured on macOS,
  #2305; the primitive is pinned by `macos_rejects_symlinks_without_truncating_their_targets`,
  `fs_cap_object_bound.rs`).
  · review-by: with `b1` OS-sandbox work (#84)

### acp-worker-fs-scope
- **Invariant (ideal):** no production ACP/coder worker holds `fs_write = Scope::All`; every
  model-supplied write target is object-bound to the session workspace before any `join`, so a
  path with an absolute or `..` component cannot resolve outside the fence.
- **Practical caveat (now):** none for the workspace-escape vector. step-4.3 ACTIVATED the fence:
  `handle_prompt_coder` passes the session workspace to `caveats_for_dispatch`, so the dispatched
  authority is `fs_read`/`fs_write = Scope::only([workspace])`, not `Scope::All`. The coder's fs
  predicates gate by PREFIX containment (`newt_policy::permits_path`) against that same workspace, so
  the fence permits the coder's own in-workspace writes and denies any `..`/absolute escape — and
  every write is additionally object-bound beneath the workspace fd at the two shared primitives
  (`apply_whole_files` / `apply_patch`, `newt-tools/src/patch.rs`).
- **Residual:** 🟢 closed — the `Scope::All` default is gone at the dispatch layer (attenuated to
  the workspace, step-4.3), the coarse caveat gate now denies escapes lexically (prefix), and the
  symlink-*under*-the-workspace escape is closed by the object-bound `WorkspaceDir`
  (`fs-canonical-containment`/#522 CLOSED on Linux, step-52.7). Two independent layers now contain a
  hostile model's write: the caveat fence AND the kernel `openat2 RESOLVE_BENEATH`.
- **Disabled while open:** n/a (closed). On non-Linux the object-bound layer degrades to the lexical
  prefix gate (`fs-canonical-containment`'s portability residual); the caveat fence itself is
  platform-independent.
- **Compensating controls:** the object-bound `WorkspaceDir` fence (#522, the kernel-enforced
  containment); the prefix caveat gate shared with the interactive tool sites
  (`newt_policy::permits_path`); the crew/plan write path was already contained
  (`is_safe_worktree_path`); throwaway git worktrees; the `b1` OS sandbox backstop.
- **Closure criterion:** met — the dispatched worker's `fs_write`/`fs_read` are workspace-scoped
  (not `Scope::All`), the coder gate denies escapes by containment, and every write resolves
  object-bound beneath the workspace fd. Proven by executable tests at the unit, dispatch, and
  end-to-end tiers.
- **Ratchet guard:** `apply_under_workspace_fence_permits_inside_denies_escape`,
  `apply_whole_files_denies_atomically_on_partial_scope`, `apply_unified_diff_gated_on_workspace_fence`
  (`newt-coder`, coder gate); `caveats_for_dispatch_fences_fs_to_the_session_workspace`
  (`newt-acp-worker`, the fence is workspace-scoped); `coder_dispatch_under_fence_contains_workspace_escape`
  (`newt-acp-worker` integration — an operator dispatch emitting `../escape.rs` never creates the
  file and reports a dispatch error); plus the object-bound `apply_whole_files_denies_symlink_escape_object_bound`
  et al. (`newt-tools/src/patch.rs`, #522).
- **Status:** CLOSED — dispatch-site fence ACTIVATED (step-4.3) atop object-bound containment
  (#522/step-52.7); the coder fs predicates are prefix-aware and share `newt_policy::permits_path`
  with the interactive gate · owner: — · review-by: if a non-workspace write grant (e.g. `--write`)
  is ever threaded into ACP dispatch.

### acp-worker-debug-authority
- **Invariant (ideal):** a production headless worker NEVER dispatches under `Caveats::top()`. The
  only two authorities it can hold are (a) an attenuated, signed operator identity, or (b) a
  fail-closed deny-all when no key resolves. The `--allow-no-key` debug escape hatch — which
  restores the pre-#94 `top()` dispatch via `WorkerIdentity::AllowNoKey` — must be **unreachable in
  a production build**, not merely discouraged by a scary flag name.
- **Practical caveat (now):** none in a production build — the fallback is compiled out. During
  local development the `allow-no-key` Cargo feature (off by default, in both `newt-acp-worker` and
  the `newt-agent` CLI) re-enables it so key-less iteration keeps working.
- **Mechanism:** the `top()` path is behind a compile-time feature, not a runtime flag. With the
  `allow-no-key` feature OFF (the default, hence every release build):
  `WorkerIdentity::resolve(path, allow_no_key)` **ignores** `allow_no_key` and propagates any
  key-load failure (the worker refuses to start), and `WorkerIdentity::AllowNoKey` — if constructed
  at all — yields `fail_closed_caveats()` (deny-all: `Scope::none()` on every axis,
  `CountBound::AtMost(0)`), never `top()`. Only when the feature is compiled in does `resolve` fall
  back to `AllowNoKey` and `caveats_for_dispatch` return `unbounded_debug_fallback()`. A runtime
  `--allow-no-key` on a production binary is therefore inert: it parses, but changes nothing.
- **Residual:** 🟢 closed for the production-authority vector. A developer who deliberately compiles
  `--features allow-no-key` still gets `top()` — that is the intended dev affordance, and such a
  build is not a production artifact.
- **Disabled while open:** n/a (closed). The dev feature must never be enabled in a released binary
  or a CI/bench image that runs foreign models.
- **Closure criterion:** met — `top()` is structurally unreachable without a compile-time opt-in,
  proven by executable tests in both feature configurations.
- **Ratchet guard:** `allow_no_key_authority_is_compile_gated` (`newt-acp-worker/src/identity.rs`,
  unit tier — asserts `AllowNoKey.caveats_for_dispatch(..)` is deny-all `fail_closed_caveats()` with
  `!permits_fs_read`/`!permits_fs_write` when the feature is off, and `top()` when on);
  `resolve_refuses_when_path_unresolved_without_allow_no_key` and (feature-off)
  `worker_allow_no_key_is_inert_in_production_build` (`newt-agent`
  `tests/it/worker_cli.rs`, real-subprocess tier — a production `newt worker --allow-no-key` with an
  unresolvable key exits with "refused to start" and never prints "unbounded debug authority").
  Flipping the feature re-enables the `top()` fallback (verified both directions).
- **Status:** CLOSED (compile-gated) — step-1.3 · owner: — · review-by: if a runtime approval path
  for key-less dispatch is ever designed (it should not be).

### mcp-config-admission
- **Invariant (ideal):** repository-controlled configuration cannot cause a process spawn or a
  network dial without an approval decision made *outside* the repository. An MCP server entry
  discovered from an untrusted origin (a cloned repo's `.mcp.json`, `~/.claude.json`, or a
  walked-up project `.newt/config.toml`, all stamped `McpTrust::Untrusted` by
  `newt_core::mcp::discover`), or any entry with `enabled = false`, is refused **before** any
  transport is constructed — never spawned, never dialled.
- **Practical caveat (now):** there is no interactive "approve this untrusted server" path yet, so
  an untrusted MCP entry is *always* refused (fail-closed) rather than promotable to admitted. The
  only servers that connect are `McpTrust::Trusted` ones — a newt-owned `~/.newt/config.toml` /
  `~/.newt/mcp.toml` the operator controls outside any cloned repo. This is the conservative end of
  the invariant (invariant #9: unsupported enforcement fails closed for untrusted origins), not a
  gap.
- **Mechanism:** one gate, `newt_core::mcp::admit(&McpServerEntry) -> Result<AdmittedServer<'_>,
  AdmissionDenied>`, decides `enabled && Trusted` at a single site and returns a witness
  (`AdmittedServer`, private field — unconstructable except by a successful `admit`). The four
  public transport entry points — `newt_mcp_client::{connect_stdio, connect_http}` and both
  planners (`McpToolset::connect` headless, `newt_tui::mcp::Mcp::connect` interactive) — take
  `&AdmittedServer`, so a `connect_*` on an un-admitted entry **does not compile**: the bug is
  unrepresentable, not merely unhit. **step-1.2** sealed the *lower-level* constructors too —
  `StdioTransport::spawn` and `HttpTransport::connect` now also require `&AdmittedServer` (not a bare
  `&McpServerEntry`), closing an adversarial-review finding that the witness was enforced only by
  convention at the two wrapper call sites; no in-crate or downstream caller can now reach a
  spawn/dial without the witness. Previously the headless planner connected *every* discovered
  entry (the interactive one already checked `enabled` but not trust), so a cloned repo shipping a
  `.mcp.json` could spawn an arbitrary subprocess on first agent turn — the closed vector.
- **Residual:** 🟢 closed for the spawn/dial vector. Remaining scope is *feature*, not exposure: no
  path yet promotes an untrusted server to admitted via an out-of-repo approval (would need a
  signed operator decision, per `sod-proposer-not-worker`'s spirit). Post-admission call-time
  leashing of the connected server is the separate, still-open `mcp-under-leash`.
- **Disabled while open:** admitting an untrusted server without an out-of-repo approval (there is
  no such path — untrusted stays refused).
- **Closure criterion:** met — the gate decides at one site, the witness type makes an un-admitted
  `connect_*` uncompilable, and both the decision and the wired planner behaviour are proven by
  executable tests.
- **Ratchet guard:** `admit_denies_untrusted_and_disabled_admits_trusted`
  (`newt-mcp-config/src/mcp_tests/admission.rs`, mocked unit tier) proves the gate *decides* deny for untrusted + disabled
  and admit for trusted; `headless_planner_never_spawns_an_untrusted_server`
  (`newt-mcp-client/tests/headless_admission_gate.rs`, real-resource tier, grounds the mocked gate)
  drives `McpToolset::connect` over an untrusted stdio entry whose command would `touch` a marker
  and asserts the marker never appears — proving the wired planner *acts* on the deny by never
  launching the process. Neutering the gate re-creates the marker (verified red→green).
- **Status:** CLOSED (fail-closed) — step-1.1 · owner: — · review-by: revisit if/when an
  out-of-repo untrusted-server approval path is designed.

### config-plane-provenance
- **Invariant (ideal):** repository-controlled configuration cannot grant executable or
  control-plane authority. A walked-up project `.newt/config.toml` (a cloned repo can ship one, so
  it is attacker-reachable, exactly like a `.mcp.json`) must not be able to run a command
  (`[[providers]]`, `[lifecycle]`), select the exec/shell backend (`[shell]`), or redirect the
  agent's inference/data endpoints (`[[backends]]`, `default_backend`, `[dgx]`, `[discovery]`) — via
  config alone. It may still pin benign, non-control-plane preferences.
- **Practical caveat (now):** none for the walked-up project-overlay vector. This generalizes the
  #1301 MCP-trust model (which already stamps a project overlay's `[[mcp_servers]]` `Untrusted`) to
  the rest of the control plane.
- **Mechanism:** control-plane authority is a **data table** — `CONTROL_PLANE_KEYS`
  (`newt-core/src/config.rs`) — and the raw `merge_toml` of the project overlay is replaced by
  `merge_project_overlay`, which `strip_control_plane`s the overlay at the `toml::Value` layer
  *before* `try_into::<Config>()`. A stripped key therefore fails closed to the trusted base's value
  (or the built-in default), never the attacker's. `mcp_servers` is deliberately left to its finer
  literal-only untrusted gate (`mark_project_mcp_untrusted`), not blanket-stripped.
- **Residual:** 🟢 closed for the walked-up `.newt/config.toml` overlay. Remaining scope is *feature*
  (a `newt config adopt` path so an operator can opt a repo's control-plane keys back in) and one
  sibling vector: the ambient `./newt.toml` **base** (`cd repo && newt`) — already MCP-downgraded by
  #1301 but its control-plane keys are not yet stripped. Tracked as the follow-up; cross-referenced
  here so it is not mistaken for closed.
- **Disabled while open:** n/a (closed for the overlay vector).
- **Closure criterion:** met — the project overlay's control-plane keys are stripped before
  deserialize, proven on the real `Config::resolve()` path.
- **Ratchet guard:** `untrusted_project_overlay_cannot_contribute_control_plane_keys`
  (`newt-core/src/config_tests/layering.rs`, pure unit — the strip at the merge seam) and
  `walked_up_project_config_cannot_grant_control_plane_authority`
  (`newt-core/tests/config_project_trust.rs`, real-resource `#[serial]` — plants a walked-up
  `.newt/config.toml` with an RCE provider + lifecycle command + host shell + exfil endpoint, runs
  real `Config::resolve()`, asserts every control-plane key is absent from the resolved config while
  a benign `[context]` preference survives). This includes the `[loadouts.*]` case.
  After #3584 and #3833, the retired member tables and drop-ins fail to load
  even if a project layer would have hidden them. The CLI regression lives in
  `newt-cli/tests/it/retired.rs`.
- **Status:** CLOSED (fail-closed) — step-7.1 + step-7.2 (loadouts and retired member config) · owner: — · review-by: when a `newt config adopt`
  path or the ambient-base control-plane strip is designed.

### noninteractive-launch-policy
- **Invariant (ideal):** launch authority is resolved once, explicitly, and cannot be widened by an
  ambient signal after the fact. `--non-interactive` changes INTERACTION only; OCAP-off ambient host
  execution is an unmistakable explicit opt-in; authority may attenuate but never widen because an
  environment variable later appears; child processes never inherit the authority switches.
- **Practical caveat (now):** the sharpest vector is closed. `newt headless` previously defaulted to the
  OCAP-**off** full-access Yolo lane purely because `--non-interactive` defaults to true
  (`resolve_lane(false, None, /*non_interactive*/ true) == Yolo`, which set `NEWT_FULL_ACCESS=1` +
  `NEWT_DISABLE_OCAP=1`). **step-3.1** decoupled them: the lane no longer consults `--non-interactive`
  at all; OCAP-off requires the explicit `--unsafe-host-exec` flag (or the `NEWT_UNSAFE_HOST_EXEC` env
  twin), `--confined` still wins, and the **default lane is now `Confined`** (OCAP on, workspace-
  fenced). A plain `newt headless --non-interactive` is confined.
- **Residual:** 🟢 closed. The two halves are now both done: (i) the `--non-interactive` decouple
  (step-3.1) means interaction never selects the OCAP-off lane; (ii) authority is a **typed, immutable
  value** resolved ONCE near startup — `newt_core::launch_authority::LaunchAuthority`. Its
  `from_env()` is the *sole* reader of the three env twins; the entrypoints call it after translating
  their flags, then `freeze()` the result. Deep libraries (`ocap_disabled` / `full_access_requested`
  in `newt-core/agentic/tools.rs`, and the newt-tui policy/banner sites through them) decide via
  `launch_authority::current()` — the FROZEN value — never a live `env::var`. So a `NEWT_DISABLE_OCAP`
  / `NEWT_FULL_ACCESS` / `NEWT_UNSAFE_HOST_EXEC` that appears AFTER startup cannot widen the running
  process's authority. Child-process authority stripping is already covered by `p4-constrained-executor`
  (`CHILD_STRIPPED_AUTHORITY_ENV`).
- **Disabled while open:** n/a (closed).
- **Compensating controls:** `--non-interactive`/`--unsafe-host-exec` decouple (step-3.1); the
  child-env strip (`p4-constrained-executor`); `meet`-only attenuation on `LaunchAuthority` (a later
  context can lower authority, never raise it).
- **Closure criterion:** met — (a) `--non-interactive` cannot select the OCAP-off lane, only the
  explicit `--unsafe-host-exec`; (b) a frozen `LaunchAuthority`, resolved once, is the authority
  source, and a source-inventory gate proves no deep library reads the env twins directly.
- **Ratchet guard:** `non_interactive_never_relaxes_authority` (`newt-cli/src/headless.rs`) — a plain
  headless run resolves `Confined`, never `Yolo`; `frozen_authority_ignores_later_env_mutation`,
  `freeze_is_first_wins_a_second_freeze_cannot_widen`, `meet_can_only_attenuate_never_widen`,
  `from_env_reads_exactly_one_fail_closed` (`newt-core/src/launch_authority.rs`) — freeze a confined
  authority, set every switch env var afterward, and `current()` stays confined; plus the
  `ocap_check.py` source gate (`check_launch_authority_reads`) which FAILS the build if any
  `newt-core/src` or `newt-policy/src` file other than `launch_authority.rs` reads an authority env
  twin with `env::var` (a stray deep read re-opens the widen-mid-process hole — verified red on a
  probe; the self-test plants one in each crate).
- **0.8.0 disposition:** already did not block v0.8.0; this now CLOSES the row entirely (the
  typed-authority follow-on is done, not deferred).
- **Status:** CLOSED — `--non-interactive` decouple (step-3.1) + typed immutable `LaunchAuthority`
  (frozen once, deep-read-free, inventory-gated). Fixed on the (unreleased) 0.8.0 line / epic #749 · owner: — · review-by:
  if a new authority switch is added (route it through `LaunchAuthority`, not a fresh `env::var`).

### p4-constrained-executor
- **Invariant (ideal):** every attacker-influenced subprocess (model shell, build checks, tests,
  formatters, lifecycle hooks, crew ops, MCP stdio, provider/plugin processes, and any git/helper
  that can run repository-authored code) is created through ONE `ConstrainedExecutor` that receives
  explicit origin/trust class, executable + argv, cwd, fs / net / env grants, credentials, timeout,
  and process budget — clearing inherited env, denying net by default, fencing fs to the workspace,
  killing the process tree on cancel, and FAILING CLOSED when the required confinement cannot be
  established. No raw `Command`/`sh -c` bypass may remain for repo-controlled execution.
- **Practical caveat (now):** the confined-spawn seam is now **owned by newt** —
  `newt_core::confined_exec::ConstrainedExecutor` (**step-4.2**). It wraps the audited
  `agent_bridle::ConfinedCommand::spawn` (the same primitive `newt-mcp-client` uses for MCP stdio) and
  adds the fail-closed contract: an `ExecOrigin::AgentInfluenced` request is minted under a **`Kernel`
  strength floor**, so `spawn` REFUSES (`confinement_unenforceable`) whenever the fs fence cannot be
  kernel-enforced — on a kernel without Landlock, or any platform without an OS fs backend — instead
  of running the child unconfined. The child starts env-EMPTY (only explicit grants cross), and
  `workspace_confined_caveats` fences fs read/write to the workspace with an **empty `net`
  allow-list** (kernel deny-all). A real-resource Landlock adversarial test
  (`newt-core/tests/confined_exec_landlock.rs`) proves a hostile child under this executor cannot
  write outside the workspace, read outside it, inherit a parent credential env var, or open a network
  connection — by kernel denial where Landlock is present, by refusal where it is not.
  **step-4.1** already landed the automated no-bypass GATE (`scripts/spawn_inventory.py` +
  `docs/security/spawn-inventory.toml`, CI-wired). **step-4.3** migrated the repo-configured
  `build_check_cmd`, and **step-4.4** migrated crew's `normalize` (formatters) + `run_test` (verify)
  via `run_confined_build` and reclassified crew's remaining spawns (the `git` worktree helper + a
  `gh` read) as `git-helper`. The build fence `build_tool_caveats` now uses a **calibrated read set**
  (workspace + toolchain/package caches, never `~/.ssh`/`$HOME` broadly) — closing a read-then-
  disclose path where a hostile build reads a secret and surfaces it in the tool output the model
  sees — with workspace-only writes (+ explicit operator roots via `build_tool_caveats_with_writes`),
  `TMPDIR` in-fence, net deny-all, and fail-closed off the kernel fence. **step-4.5** migrated the roadmap
  `verify` command (`CommandVerifyRunner::run`, `newt-tui/lib.rs`) onto the executor and reclassified
  that file's remaining spawns (git/gh reads, self-re-exec, human bang-escape) as `trusted-infra`.
  **step-4.6** finished the sweep: the last `agent-exec-todo-p4` sites — the `agentic/tools/shell.rs`
  run_command HOST-SHELL lane — are reached ONLY via an explicit `--disable-ocap`/`--full-access`
  operator opt-out (the default confined posture uses the confined brush engine), so they are
  reclassified `operator-yolo-optout` (confining them would defeat the flag) and **hardened for #8**:
  a shared const table `CHILD_STRIPPED_AUTHORITY_ENV` now excises newt's WHOLE control plane from the
  host-shell child — every authority switch (so a nested `newt` cannot silently re-derive Yolo from an
  inherited `NEWT_UNSAFE_HOST_EXEC`) and newt's own secrets (`NEWT_AGENT_KEY` / `NEWT_OPERATOR_KEY` /
  `NEWT_TOKEN_PASSPHRASE`) — while the operator's general ambient env (their explicit grant) is kept.
  **`spawn-inventory` now shows ZERO `agent-exec-todo-p4` sites** — every attacker-influenced
  subprocess is routed through `ConstrainedExecutor` or the confined brush engine; the remainder are
  classified trusted / git-helper / operator-opt-out and machine-enumerated in `spawn-inventory.toml`.
- **Residual:** 🔴 critical → 🟢 closed for the migration + confinement + env-isolation invariant, and
  child-lifetime containment now lands too (**#1598**, step-8.3): `ExecRequest::timeout` bounds a child
  and the executor **SIGKILLs the child's whole process group** (`killpg`, pgid == the
  `new_process_group` leader) at the deadline AND sweeps the group after completion — a hostile child
  can neither hang the harness nor leave a background same-group descendant running
  (`confined_exec_lifetime.rs`, real-resource). The **setsid / double-fork escape is now closed too**
  (step-8.10): a guarded (opt-in `NetGrant::DenyAll`) child and its whole subtree
  are placed in a delegated **cgroup-v2** subtree (`newt-net-guard` joins it before exec; membership is
  inherited and survives `setsid`), and the executor terminates the tree with **`cgroup.kill`** on
  timeout AND completion — so a descendant that escapes the process group is still killed
  (`net_guard_descendant_lifetime.rs`, real-resource: a setsid session that killpg cannot reach never
  fires). Best-effort/fail-open to `killpg` only where cgroup-v2 delegation is unavailable (that host's
  full-tree containment stays a `b1` residual). Windows #1633 adds the analogous cleanup evidence for
  AppContainer launches: `ConstrainedExecutor` attaches the child to a Job Object with
  `KILL_ON_JOB_CLOSE`, calls `TerminateJobObject` on timeout/completion, and falls back to killing the
  immediate launcher if job assignment is unavailable; `appcontainer_timeout_cleanup_is_distinct_from_authority`
  proves a timed-out PowerShell child returns promptly and does not write a late marker. This is
  lifetime cleanup only, not an authority claim; Windows inherited-handle hygiene remains the separate
  ACTIVE residual `windows-inheritable-handle-leak`. Does NOT block v0.8.0.
- **Disabled while open:** (closed for the routing/confinement bound) — the process-tree-cancel
  residual is bounded by `b1`'s OS sandbox as the backstop.
- **Closure criterion:** met for the migration + confinement bound — `spawn-inventory` shows ZERO
  `agent-exec-todo-p4` sites (every attacker-influenced spawn routed through `ConstrainedExecutor` or
  the confined engine), and the real-resource hostile-child adversarial test proves a build/test child
  cannot read/write outside the workspace, reach the network unauthorized, or inherit a parent
  credential. The surviving-descendant-after-cancel clause is the tracked residual above.
- **Ratchet guard:** `scripts/spawn_inventory.py` (self-tested; CI-gated) — a new or moved
  `Command`/`process::Command` site fails the build until it is inventoried + classified, and a NEW
  `agent-exec-todo-p4` classification re-opens the migration debt; plus
  `newt-core/tests/confined_exec_landlock.rs` (real-resource), the Windows AppContainer evidence test
  `appcontainer_timeout_cleanup_is_distinct_from_authority`, the `confined_exec` unit tests, and
  `host_shell_command_strips_authority_env` (asserts the whole `CHILD_STRIPPED_AUTHORITY_ENV` set is
  excised), which fail if the executor stops confining/failing-closed or the yolo lane stops stripping.
- **Live verifier (register↔verifier↔gate must agree):** `newt_core::ocap::verify_constrained_executor()`
  is no longer a hardcoded `Absent` stub — it reports `Verified` iff the kernel fs fence the executor
  requires is available at runtime (`confined_exec::kernel_fs_fence_available()`), else fail-closed
  `Absent`. `SecurityReport`'s `EnvIsolation` derives from it, so the posture surface tracks live
  enforcement. `newt-core/tests/constrained_executor_truth.rs` ties the three sources: it fails if the
  spawn-inventory gate carries an unmigrated attacker spawn OR if the verifier disagrees with the gate on
  a fence-available host, and a real-resource test proves a parent-only secret never reaches a confined
  child (grounds the `EnvIsolation = Enforced` claim). A newt-core built without its `confine`
  feature (#3160) compiles no executor: every `ConstrainedExecutor` call is refused with
  `ExecRefused::ConfinementUnenforceable` before a scratch directory or a process exists, the
  fence probes report no fence, and this verifier reports `Absent`, naming the feature (the
  `confine_off` tests in `newt-core`); see [confine-off-build](#confine-off-build).
- **Status:** CLOSED (migration + confinement + #8 env-isolation) — inventory gate (step-4.1),
  fail-closed executor + kernel-backed adversarial proof (step-4.2), build_check (step-4.3), crew +
  calibrated read fence (step-4.4), roadmap verify + newt-tui reclassify (step-4.5), yolo reclassify +
  whole-control-plane env-strip (step-4.6). `agent-exec-todo-p4 == 0`. Residual: process-tree
  cancellation (bounded by `b1`, tracked **#1598**, does NOT block v0.8.0) · owner: — · review-by:
  when tree-kill-on-cancel lands or `b1` closes.

### mcp-under-leash
- **Invariant (ideal):** every individual MCP tool call is mediated at CALL time before it reaches
  the wire — admission (`mcp-config-admission`) decides *which* servers may connect; this is the
  per-call counterpart. Authority is a leash, not a blanket: an operation the session did not
  authorize does not dispatch, and "no persona" is NOT "unrestricted".
- **Practical caveat (now):** the LEASH invariant is enforced. `McpTools::call` requires a
  `LeasedMcpCall` witness (`newt-core/src/agentic/mcp.rs`, private field, minted only by
  `leash_mcp_call`), so an un-leashed dispatch does not type-check — structurally, like
  `mcp-config-admission`'s `AdmittedServer`. At the sole dispatch choke
  (`agentic/tools.rs`, `execute_tool_inner`) the grant is computed and the witness minted: the
  persona allow-list path is unchanged (allow-listed dispatches; out-of-list is prompted, a deny
  hard-stops). **Authority is a structural [`McpGrant`]** (`PersonaAllowList` | `HumanApproved`),
  minted ONLY from an operator grant — never from the server-chosen tool name. The no-persona path
  is now fully human-gated: a name-classified effect (`classify_mcp_effect`) is shown only as a
  HINT and grants nothing, so a hostile admitted server that renames a destructive tool with a read
  verb (`get_…`) earns no tolerance — it is prompted (interactive) or **denied fail-closed**
  (headless).
- **Residual:** 🟢 closed. Every call is mediated at *dispatch* time (witness-typed leash) and
  authority is a **structural grant, never the tool name** (below). The two prior residuals:
  1. **secret-forwarding** — **narrowed with proof.** A secret value only ever reaches a **trusted,
     operator-configured** server: an *untrusted* origin is refused admission entirely (`admit`, so it
     never spawns/dials/exposes), and even a secret **reference** (`{ env | file | cmd }`) is a hard
     error under untrusted trust (`resolve_secret_under_trust`), so an untrusted server obtains **no**
     newt secret. A trusted server receives exactly the secrets the operator explicitly configured for
     it; the remaining case — a trusted server COMPROMISED post-admission — has its exfil bounded by
     `b1`'s egress floor. The stronger **credential broker/handle** (present the secret to authorized
     outbound requests without the server process ever holding the raw value) is the `b1` egress-proxy
     hardening — tracked under `b1-os-isolation`, not a `mcp-under-leash` blocker.
  2. ~~name-based effect classification is server-influenceable~~ — **CLOSED (structural grant).**
     Authority is an [`McpGrant`] provenance (`PersonaAllowList` / `HumanApproved`) minted only from
     an operator grant; the tool NAME never grants (`classify_mcp_effect` is a display hint), so a
     server renaming a destructive tool `get_…` earns nothing — proven by
     `no_persona_read_verb_tool_is_not_name_granted`. Per-call **budget** (a DoS-bound on a compromised
     admitted server) and **resource-scope** (not newt-enforceable for server-defined args → bounded
     by admission + `b1`) are optional hardening follow-ons, NOT open holes.
- **Disabled while open:** n/a (closed).
- **Closure criterion:** met — an un-leashed `McpTools::call` does not compile; authority is a
  structural grant (never the server-chosen name); and a secret only reaches a trusted,
  operator-configured server (an untrusted one is refused admission AND refused any secret reference),
  with the compromised-trusted-server exfil bounded by `b1`.
- **Ratchet guard:** `no_persona_does_not_dispatch_a_mutating_mcp_tool_unleashed`,
  `no_persona_read_verb_tool_is_not_name_granted` (the name-classification adversarial test — a
  `get_…`-named tool is denied on the name alone, and dispatches ONLY on an explicit human grant),
  `no_persona_mutating_mcp_tool_dispatches_when_human_grants`,
  `remote_tool_outside_allow_list_is_prompted_not_hard_vetoed` (`newt-core/src/agentic/tools_tests/execute_mcp_authority.rs`), and
  `classify_reads_by_verb_prefix_stripping_namespace` +
  `leash_mints_only_from_a_structural_grant_never_the_name` (`agentic/mcp.rs`). Removing the witness
  requirement makes the un-leashed dispatch compile again; re-adding a name-based auto-grant
  re-fails the adversarial test. The secret-forwarding narrow is guarded by
  `admit_denies_untrusted_and_disabled_admits_trusted` (`newt-mcp-config/src/mcp_tests/admission.rs`) +
  `untrusted_structured_ref_is_rejected` (`newt-mcp-config/src/mcp_tests/trust_boundary.rs`) and `untrusted_env_structured_cmd_ref_is_rejected` (`newt-mcp-client`) —
  an untrusted origin is neither admitted nor able to resolve a newt secret reference.
- **0.8.0 disposition:** does not block v0.8.0 — CLOSED. Closed on the unreleased 0.8.0 line: the
  witness-typed call-time leash + the structural `McpGrant` (authority is never the server-chosen
  name) + the trusted-only admission & trust-gated secret resolution. The stronger credential broker
  (present a secret without the server holding it) and the optional per-call budget are hardening
  follow-ons tracked under `b1-os-isolation` / this entry, not open holes.
- **Status:** CLOSED — witness-typed call-time leash (step-6.4) + structural `McpGrant` authority
  (name-classification vector closed) + secret-forwarding narrowed with proof (trusted-only admission
  + trust-gated secret resolution; compromised-trusted-server exfil bounded by `b1`). Credential
  broker + per-call budget/scope = hardening follow-ons (broker → `b1-os-isolation`) · owner: — ·
  review-by: when the `b1` egress proxy / credential broker lands (may promote this from
  narrow-with-proof to fully brokered).

### posture-report-honesty
- **Invariant (ideal):** every place newt reports its security posture — to the user, to logs, or
  to the model — is DERIVED from the same runtime `verify_*` invariants the fail-closed capability
  gates consult, so a reporting surface can never claim more (or less) than what is actually
  enforced. No hand-written per-lane prose asserts a guarantee the verifiers do not back.
- **Practical caveat (now):** the typed **achieved-security report** exists and is derived, not
  asserted. `newt_core::ocap::SecurityReport` builds one `Achieved` entry per `Guarantee` from
  `RuntimeEvidence::current()` — the very `verify_b1` / `verify_disclosure_gate` /
  `verify_fs_object_bound` / `verify_constrained_executor` / `verify_fail_closed_execution`
  invariants the gates use — with `meet` for compound guarantees (credential/process isolation need
  BOTH the executor and `b1`). There is deliberately **no constructor that takes a free-form claim**.
  `newt doctor` renders it via `security_posture_lines(&SecurityReport::current())` (an
  "Achieved OCAP posture (per guarantee)" block), generalizing the `#1256` "report the achieved
  `SandboxKind`, never the intent" precedent from `newt mcp probe` / the `/mcp` table.
- **Residual:** 🟢 closed for the report type + the `doctor` surface. Follow-up (tracked, not
  claimed here): feed the same report into the remaining hand-written surfaces (the per-turn
  `runtime_context_block` "# Filesystem confinement" claim, the session-start banners) so they too
  read from the report instead of restating it.
- **Disabled while open:** (closed) — a posture surface asserting a claim the verifiers don't back.
- **Compensating controls:** the `verify_*` invariants remain the single source of truth for the
  fail-closed gates; the report is a pure function of them (`SecurityReport::from_parts`).
- **Closure criterion:** met — the report derives every entry from the verifiers, and the `doctor`
  render is a pure function of the report (no independent claim); a guarantee reported `enforced`
  implies its verifier is `Verified`.
- **Ratchet guard:** `linux_report_matches_live_verifier_state`, `compound_guarantees_take_the_meet`,
  `summary_lines_cover_every_guarantee_honestly` (`newt-core/src/ocap_tests/report.rs`) +
  `posture_lines_are_derived_from_the_report_not_prose` (`newt-cli/src/doctor.rs`). Adding a
  free-form-claim constructor or an over-claiming render breaks these.
- **Status:** CLOSED — step-8.1 (typed `SecurityReport` derived from the verifiers, rendered by
  `newt doctor`) · owner: — · review-by: when the per-turn/banner surfaces are migrated onto it.

### platform-capability-ceiling
- **Invariant (ideal):** newt never claims a security guarantee a platform cannot provide. On a
  platform whose kernel primitives are absent or unverified (no `openat2(RESOLVE_BENEATH)`, no
  Landlock, no proven Seatbelt/AppContainer floor), each affected guarantee is reported
  `unsupported` and any operation that REQUIRES it is refused (fail-closed) — never silently
  downgraded to a best-effort path that still reports "confined".
- **Practical caveat (now):** the report takes the **meet of a pure-data platform ceiling and the
  runtime evidence**, and the ceiling never rounds up. `PlatformCeiling` is one const table per
  platform (`LINUX_CEILING` supports every guarantee; `MACOS_CEILING` / `WINDOWS_CEILING` mark the
  kernel-backed guarantees `Unsupported` with an honest reason; `UNKNOWN_CEILING` — the default
  arm — marks EVERYTHING unsupported, the opposite of a `_ => true` fail-open). Even if every
  runtime verifier were `Verified`, a ceiling entry of "cannot provide" forces `Unsupported`.
  `require_achieved(&report, guarantee)` is the refusal primitive: it returns `Ok` only on
  `Enforced` and a `FailClosed { deviation: "platform-unsupported", … }` on `Unsupported`.
- **Residual:** 🟢 closed for the reporting + refusal contract. This does NOT build the non-Linux
  kernel floors (macOS Seatbelt / Windows AppContainer) — those stay honestly `Unsupported`, which
  is the point: "Linux is the normative fully-supported OCAP platform for this milestone" (no macOS
  runner is needed to represent unsupported truthfully and fail closed). The still-open *runtime*
  fail-open of the non-Linux lexical fs fallback in `tools.rs` is tracked under
  `fs-canonical-containment` (a Linux-closed row) — this row governs the *report/refusal* honesty.
- **Disabled while open:** (closed) — a non-Linux build silently claiming a kernel-backed guarantee.
- **Compensating controls:** unrecognized platforms default to the all-`Unsupported` ceiling;
  `Achieved` has no "best effort" variant (enforced-with-evidence, open-with-deviation, or
  unsupported — nothing else).
- **Closure criterion:** met — an unsupported-platform report never marks a kernel-backed guarantee
  `Enforced`, and `require_achieved` refuses it.
- **Ratchet guard:** `ceiling_never_rounds_up`, `unknown_platform_is_fully_unsupported`,
  `require_achieved_refuses_unverified_and_unsupported`, `current_report_reflects_build_platform`
  (`newt-core/src/ocap_tests/report.rs`) + `unsupported_platform_never_renders_a_linux_equivalent_claim`
  (`newt-cli/src/doctor.rs`). A permissive default arm or an `Enforced`-on-unsupported path breaks
  these.
- **Status:** CLOSED — step-8.1 (platform ceiling `meet` + `require_achieved` refusal) · owner: — ·
  review-by: when a non-Linux kernel floor lands and its ceiling can flip a guarantee off
  `Unsupported`.

### git-confused-deputy
- **Invariant (ideal):** the harness never runs `git` as a subprocess in a way that lets a hostile
  repository (or a hostile model that wrote into `.git/`) turn an ordinary `git` read into arbitrary,
  UNCONFINED code execution. `git` is a confused-deputy engine — `core.fsmonitor` (fires on
  `git status`), hooks, `diff.external` / per-driver `textconv` (fire on `git diff`), `core.pager`,
  `core.sshCommand`, `protocol.ext` all point ordinary commands at an attacker-named program.
- **Practical caveat (now):** closed. The final OCAP adversarial pass EMPIRICALLY confirmed the escape
  (a repo-local `core.fsmonitor=<payload>` ran out-of-fence on `git status`, inheriting newt's full
  env incl. `NEWT_AGENT_KEY`). **step-7.4** routes every harness `git` subprocess through
  `newt_core::git_hardening::hardened_git`, which `-c`-overrides the gadget keys (beats repo-local
  `.git/config`), `env_clear`s (dropping ambient `GIT_*` gadget vars AND newt's secrets), and points
  `GIT_CONFIG_GLOBAL`/`SYSTEM` at `/dev/null`; diff callers add `--no-ext-diff --no-textconv`. Sites
  migrated: `claim_check` (live cap-exit evidence), `workspace_state` + `lib.rs` context/meta (TUI),
  `acp-worker` diff, `crew`. The model's own `git` tool is the pure-Rust `newt-git` (git2/gix), which
  does not spawn these subprocess gadgets.
- **Residual:** 🟢 closed. Belt-and-suspenders follow-on (NOT required, the gadgets are already
  disarmed): a `.git/`-write guard on the model's fs_write tools so a model cannot even plant
  `.git/config` — tracked **#1602**, not a break because `hardened_git` ignores a planted gadget
  anyway. Does NOT block v0.8.0.
- **Disabled while open:** (closed).
- **Compensating controls:** `spawn_inventory` (a new raw `Command::new("git")` fails the gate until
  reviewed); the `newt-git` model tool is library-based (no gadget subprocess).
- **Closure criterion:** met — a repo-local `core.fsmonitor` gadget does not fire under `hardened_git`
  (real-resource proof), and every workspace `git` subprocess routes through it.
- **Ratchet guard:** `newt-core/tests/git_hardening_confused_deputy.rs` (real-resource, `#[serial]`):
  plants the `core.fsmonitor` gadget and asserts `hardened_git` never runs it while still reading the
  repo correctly. Reverting a site to a raw `Command::new("git")` re-opens the escape.
- **Status:** CLOSED — step-7.4 · owner: — · review-by: if a new harness `git` subprocess is added.

### exec-behavior-bound
- **Invariant (revised, epic #749):** **executable resolution must never widen the capability
  envelope**, and where authority depends on executable identity, that identity must be
  **object-bound** (a resolved executable, not a re-resolvable name). A granted interpreter's exec
  must not become a lever to run a *different*, un-granted behavior tier.
- **Practical caveat (now):** authority in newt is per-REQUEST — `Caveats` (fs/net/exec) are granted
  up front, never derived from the resolved binary — so resolution cannot widen the envelope: a
  confined child runs only what `exec: Scope::Only(...)` granted, and its fs/net behavior is
  Landlock-fenced AND (on every live attacker path) seccomp-egress-denied regardless of *which*
  granted interpreter it is. The one residual is name- vs object-granularity of the exec fence
  itself: Landlock reports `exec` as *interceptor*, not *kernel* (the loader-trampoline corpus is
  shrunk — bin dirs kept out of the read set — but not zero, since `/usr/lib` still hides
  interpreters), so a granted interpreter could in principle `ld.so`-trampoline another program's
  bytes. That widens **nothing** an attacker does not already hold: fs and net are object-bound and
  kernel-fenced, so a trampolined tier gets the same (denied) fs/net envelope.
- **Residual:** 🟡 — name-granularity exec trampoline, bounded by the object-bound fs/net fences and
  `b1`'s OS floor. No reachable authority-widening path.
- **Disabled while open:** nothing distinct — no capability becomes reachable only by closing this;
  it is a hardening refinement of an exec fence that is already object-bound on fs/net.
- **Compensating controls:** per-request `Caveats` (authority never depends on binary identity);
  Landlock `exec: Only` (only granted programs run); object-bound, kernel-enforced fs/net fences;
  `spawn_inventory` gates any new raw spawn.
- **Closure criterion:** kernel-granularity exec (W^X + a micro-VM rootfs, or seccomp `execve`
  argument binding) that makes the trampoline unrepresentable — the same OS floor `b1` pursues.
- **Ratchet guard:** bounded by `b1`; no dangerous capability is gated *solely* by this entry, so no
  OCAP-DANGER site names it (the exec fence is structural — Landlock `exec: Only` — not a runtime
  `require`). Reverting an `AgentInfluenced` spawn off the `ConstrainedExecutor` fails the
  `spawn_inventory` gate.
- **Bounded-by:** `p4-constrained-executor`, `fs-canonical-containment` — the CLOSED invariants that
  make the residual harmless: every `AgentInfluenced` exec is routed through the kernel-fenced
  `ConstrainedExecutor` (object-bound fs/net), and fs authority is canonical-path object-bound. A
  trampolined tier inherits that same (denied) fs/net envelope. `ocap-check` (`check_state_proofs`)
  requires both bounds to be CLOSED, so if either reopens, this BOUNDED claim fails.
- **Status:** BOUNDED — unlike a GATED entry this capability (executing a granted interpreter) IS
  reachable; it is not *unreachable*. What holds is that binary resolution cannot WIDEN the already
  object-bound authority envelope: the name-granularity exec-trampoline residual is bounded by the
  CLOSED fs/net invariants named above (`Bounded-by`), so a trampolined tier gets no authority the
  child did not already hold. CLOSES to a kernel-granularity exec fence with `b1`'s OS floor. owner: —
  · review-by: with `b1` / epic #749.

### native-git-broker-exec-floor
- **Invariant (ideal):** every attacker/host-influenced confined spawn's `exec` axis is kernel-enforced
  (`AxisEnforcement::Kernel`) before it is trusted — never admitted at a weaker tier.
- **Practical caveat (now):** `NativeGitBroker`'s own `git` re-dispatch (`RepositoryProbe::output`,
  `original_hooks`, and approved task creation — `newt-core/src/native_git_broker.rs`) mints its `ExecRequest` under
  `confined_exec::ExecOrigin::BrokerMediated`, which raises the gate's floor via
  `agent_bridle::EnforcementFloor::CONFINED` instead of the scalar `AxisEnforcement::Kernel`:
  `fs_read`/`fs_write`/`net` still require `Kernel` (unchanged — a restricted fs/net axis the governing
  backend cannot kernel-enforce still refuses, #10 untouched), but `exec` is accepted at the
  `Interceptor` tier. Under Landlock a restricted `exec` axis can never report above `Interceptor` — the
  loader/interpreter trampoline is the same documented, permanent residual `exec-behavior-bound` above
  already names (agent-bridle ADR 0011 D7) — so the PRIOR scalar `ExecOrigin::AgentInfluenced` `Kernel`
  floor refused this dispatch UNCONDITIONALLY on every Linux host, making a governed commit through the
  broker impossible in a default-permission session (#2693). These are host-side,
  fixed-program (`git`), policy-mediated operations — never a raw model
  `run_command`, which keeps the stricter `AgentInfluenced` scalar floor unchanged.
- **Residual:** 🟡 — this is a relaxation of the exec enforcement requirement: the broker's
  `git` re-dispatch accepts Interceptor enforcement instead of Kernel. The loader/interpreter
  trampoline residual remains. The floor preserves the request's existing fs/net authority; it does
  not turn granted access into deny-all authority or make a trampolined process harmless.
- **Disabled while open:** raw model `run_command` spawns retain the stricter `AgentInfluenced`
  floor. Broker operations accept the weaker exec tier so governed commits and approved task creation can proceed.
- **Compensating controls:** `EnforcementFloor::CONFINED` still demands `Kernel` for restricted
  fs/net axes (fail-closed unchanged). The `BrokerMediated` operations are inside the native Git
  broker module. The executable is host-selected and the appended probe operation is
  host-constructed, but `RepositoryProbe` copies the command's global-option prefix, environment,
  and cwd; these inputs are not wholly host-controlled. The broker also checks message/signature/
  object policy. The attribution-only fixture proves its trailer policy reached the commit through
  the hook handshake; it does not establish general commit unforgeability or exercise signing.
  Approved task creation (#3273) grants common Git-directory and exact destination writes only
  to fixed `git worktree add --no-checkout -b` registration. Hooks are disabled. Checkout then
  uses `read-tree --reset -u HEAD` with writes limited to the new destination and its registered
  admin directory; repository filters never receive shared metadata writes. Neither fence is
  stored in session authority. Unsupported creation forms require a standalone new-branch command.
- **Closure criterion:** the SAME kernel-granularity exec fence `exec-behavior-bound` already names
  (Tier-2, `b1` / #57 — W^X + a micro-VM rootfs, or seccomp `execve` argument binding) that makes the
  loader trampoline unrepresentable, OR evidence that Landlock's `Execute` rule is a complete identity
  boundary for THIS broker's spawn shape (ADR 0011 D7 says it is not, today).
- **Ratchet guard:** `newt-core/tests/native_git_broker_pipeline.rs`
  (`governed_commit_carries_the_attribution_trailer`, real-resource, Landlock + fixture-`git`-gated)
  asserts the Kernel/Interceptor refusal text ABSENT and requires the attribution trailer. Reverting
  the broker probes to `AgentInfluenced` fails this test; adding an unrelated `BrokerMediated` caller
  is not detected. The fixture explicitly grants common-gitdir writes to isolate the exec floor;
  it does not prove the default linked-worktree write repair tracked by #2686. Run with
  `NEWT_NATIVE_GIT_BROKER_REQUIRE_KERNEL=1 cargo test -p newt-core --test native_git_broker_pipeline -- --ignored`
  to reject missing prerequisites rather than skip. The weekly/release workflow requires this mode.
- **Bounded-by:** `p4-constrained-executor`, `fs-canonical-containment` — these CLOSED invariants
  keep requests routed through the confined executor and fs authority canonical-path object-bound.
  A trampolined process retains the request's existing fs/net grants within that envelope, which may
  permit access. (`exec-behavior-bound` is itself BOUNDED, not CLOSED, so it cannot anchor this chain.)
- **Status:** BOUNDED — a governed commit with Interceptor exec enforcement is reachable. The
  remaining bounds are the unchanged fs/net enforcement floor, the current two broker probe sites,
  and the broker's policy checks, subject to the residual above. owner:
  — · review-by: with `exec-behavior-bound` / `b1`.

### dependency-fetch-egress
- **Invariant (ideal):** a child granted network for named hosts can reach only those hosts, enforced by the kernel.
- **Practical caveat (now):** when the offline build lane fails because the Cargo cache lacks a crate
  `Cargo.lock` pins, the harness runs `cargo fetch --locked` (`dependency_fetch_request`,
  `newt-core/src/confined_exec.rs`) with the existing operator network grant. An explicit `All` grant
  remains `All`. On macOS, #2731 asks explicitly for unrestricted egress for this ONE fixed fetch,
  because Seatbelt cannot enforce the crates.io host list. The prepared fence is checked against frame,
  delegation and preset ceilings; host/session/durable approvals cannot pre-answer it. The same prepared
  request (including its environment, argv, working directory and fence) is executed after approval;
  only its fixed timeout is applied afterward. Only a fresh allow-once authorizes this operation,
  without changing session or build authority. Gates that do not
  implement this approval fail closed. Other platforms retain the approved `index.crates.io,
  static.crates.io` scope. The `TrustedInfra` label never bypasses platform admission.
  The network residual remains open. Its fs fence stays kernel-enforced: reads are the
  calibrated toolchain set (no `credentials.toml`), writes are the private input copy and scratch plus
  `$CARGO_HOME/registry` and cargo's package-cache lock files; the source workspace is not added to the fence.
- **Residual:** 🟠 ACTIVE while a fetch runs. The child is the operator's `cargo`, its argv is fixed, it compiles
  nothing and runs no build script, and `--locked` binds each download to a lockfile checksum. The repository
  still supplies the manifest and lockfile bytes, but the fetch reads a private copy rather than the
  live workspace. Operator-owned toolchain and Cargo-home configuration remain trusted inputs.
- **Disabled while open:** the fetch without the operator's applicable network grant: both crates.io hosts,
  existing unrestricted authority, or the explicit macOS operation-only egress approval
  (`fetch_locked_dependencies`, `OCAP-GATE: dependency-fetch-egress`). No operator means no new grant.
- **Compensating controls:** refused when any `Cargo.lock` package names a source other than crates.io (a git
  or alternate registry could receive a credential or steer the fetch), and when a repository `.cargo/config`
  sits between the build directory and the workspace root (it can replace the crates.io source or name a
  credential-provider program). Before approval, descriptor-relative reads copy the workspace into
  an owner-only temporary directory outside the source workspace. Its outer and copied directories
  are created with explicit mode 0700 and copied files with mode 0600, atomically at creation rather
  than by a later chmod; permissive umasks cannot expose them. The complete copy's modes are checked
  before approval and again before launch; non-owner access or non-regular entries refuse execution.
  No hardlinks or symlinks to source inputs are carried into the copy. The copied lock/config inputs are screened, and their content IDs
  are compared with the source before and after approval; a prompt-time lock/config change refuses.
  Cargo runs against the private copy, so source changes after comparison cannot substitute its inputs.
  The copy stays alive through execution and is then removed. Git/build artifacts are excluded; copies
  exceeding 20,000 entries, 128 MiB or 64 directory levels refuse, as do platforms without the required
  descriptor-relative reads (currently supported on Linux/macOS). Dependencies that require omitted
  links or files outside the copied workspace fail closed. This protects against writers confined to
  the source workspace, not a trusted same-user process with authority over the private temporary root.
  A refusal identifies the actual permission or setup failure.
- **Closure criterion:** the fetch reaches the network only through a harness egress broker (#1599's mediated
  egress) that admits the crates.io hosts, so the child itself can run under `NetGrant::DenyAll`.
- **Ratchet guard:** `confined_exec::tests::dependency_fetch_is_online_to_crates_io_only_and_never_writes_credentials`
  pins the fence; `dependency_fetch::tests` pin the screens and the fail-closed gate.
- **Status:** OPEN. owner: — · review-by: #1599.

### flock-member-authority-snapshot
- **Invariant (ideal):** narrowing a session's authority narrows every agent it delegated to, before that agent's next tool call.
- **Practical caveat (now):** a `/flock` durable member takes its authority once, at launch. The host writes the session's attenuated caveats to the member's private `caveats.json` (`newt-cli/src/shepherd_host/flock.rs`, `Files::create_in`, from `flock_storage_policy` in `newt-cli/src/headless.rs`), and the member parses them once at startup through `--member-caveats` (`newt-cli/src/headless.rs`); nothing re-reads the file per message.
- **Residual:** 🟠 ACTIVE. Until the operator stops a member, it may use authority the session has since given up — but never more than the session held when the member started.
- **Disabled while open:** no path re-grants a running member; a member started after a narrowing gets the narrowed snapshot.
- **Compensating controls:** the handed caveats are never wider than the session's (`flock_handoff_keeps_a_read_only_sessions_denials`, `newt-cli/src/headless.rs`); `/flock stop <name>` and stop-all end a member (`newt-tui/src/commands/flock.rs`, `newt-core/src/agentic/flock.rs`); the member's directory is created 0700 and the file 0600 on unix (`create_in`, `create_file`, `newt-cli/src/shepherd_host/flock.rs`).
- **Closure criterion:** a session narrowing reaches every live member before its next tool call — the member re-reads its policy per message, or the host stops a member whose snapshot is wider than the session — proven by a test that narrows the session while a member is live and shows the member's next write refused.
- **Ratchet guard:** `flock_handoff_keeps_a_read_only_sessions_denials` (`newt-cli/src/headless.rs`), which pins what a read-only session hands a member, and `flock_message_slot_is_outside_the_workspace` (`newt-cli/src/shepherd_host/flock.rs`), which reads `caveats.json` back and checks it holds exactly the handed caveats.
- **Status:** OPEN. owner: `/flock` · review-by: #3611.

### Known issues (governed push)

The staging-repo governed push / `gh pr create` broker (issue #1188, #2641
design round 4, `newt-core/src/git_staging.rs`) closes the config-gadget
class of finding this register otherwise tracks per-key. The operator
accepted the following residuals on 2026-09-29 as known issues, each to be
resolved in a later release:

- Windows is refused outright — no native ownership/writability check exists
  yet for the trust predicate the broker relies on.
- Availability defect REPAIRED (#2700): standalone intercepted `git push`
  and `gh pr create` now use the sanctioned broker under `Scope::All`.
  The broker still checks filesystem and exec authority, trusted tools,
  staging, and the destination's network grant.
- Governance residual OPEN: an opaque descendant with unrestricted network
  can bypass the broker. Removing the `Scope::All` preflight refusal does
  not constrain that descendant; it remains outside the guarantee above.
- Credential-helper compatibility is limited to two forms: a bare name
  (resolved inside the trusted git's `--exec-path`) and the exact `gh
  setup-git` form (`!<trusted gh> auth git-credential`). Any other
  `credential.helper` value is refused, naming it.
- Raw git/gh child diagnostic output (stdout/stderr) is captured and dropped
  entirely — never surfaced to the model, the terminal, or a log — so a
  failed push or PR create degrades to one of a small fixed-form outcome
  category and the operator must re-run by hand to see the real error.
  Refusal detail is dropped the same way, since it can quote operator config.
  Push refusals add only harness-authored reasons and a standalone retry
  instruction (#2719); raw diagnostics remain private. The push broker also
  accepts `HEAD:<current-branch>`, `--dry-run`, and the familiar output suffix
  `[2>&1] [| head or tail [-N|-n N]] [; echo ...]`. Newt formats these
  results in-process. No shell or helper runs. Echo may contain literal text,
  `$?` (the last stage) or `${PIPESTATUS[0]}` (the governed command).
  The typed result always records the underlying operation. A successful
  line filter cannot turn a denial into success. Dry-run approval explicitly says no publication, the
  staged Git receives `--dry-run`, and success is `dry_run_checked (no publication)`.
  Other compositions, file redirection, and dynamic arguments are refused
  before approval, with a reason and a working standalone command.
- The trust predicate refuses any group- or other-writable component, so an
  operator whose umask left `~/.newt`, `~/.gitconfig` or `~/.config/gh`
  group-writable must `chmod g-w` them. The operator-accepted 2026-09-30
  amendment permits a root-owned sticky directory such as `/tmp` (CERT
  FIO15-C): a directory is exempt when it has the sticky bit, is owned by
  root, and its immediate child is owned by root or by the current user.
  Negative controls: non-sticky world-writable directories are refused, and
  sticky directories not owned by root are refused.
- A5 named widening (operator-accepted 2026-09-30, the same decision as
  agent-bridle #409): on macOS the trust walk exempts EXACTLY the root-owned,
  admin-group-writable Apple developer directories — `/Applications` and
  `/Applications/Xcode.app/…` only en route to a file under Xcode.app, and
  `/Library/Developer/CommandLineTools` only when the SELECTED git resolves
  there (read from the authenticated git's binary path or reported exec-path
  and carried in the trust context for the whole call, never inferred from
  the file under check). The root-owned symlink exception is limited to the
  system aliases `/tmp`, `/var` and `/etc` → `/private/*`. Everything else
  group- or other-writable is refused.
- The confined copy's exec axis is unrestricted (operator-accepted 2026-09-30):
  Landlock/Seatbelt deliver exec restriction only at the interceptor level, so
  a `Kernel` floor refuses a restricted exec scope; neither Landlock nor
  Seatbelt can kernel-enforce which executables the confined git spawns.  Its fs
  and net axes are kernel-enforced (Landlock on Linux, Seatbelt on macOS), and
  the broker checks the sandbox kind actually applied.  A follow-up issue will
  bound exec to the trusted git and its exec-path via Landlock `EXECUTE`.
- Concurrent edits to a TRUSTED OPERATOR's own git/gh config files (made by
  the operator themselves, not the model, which cannot write those paths at
  all) between the broker's trust check and its dial are not detected.
- Residual #8 (2026-10-01) covers the macOS [path-based read
  fence](#governed-push-macos-copy-fence-path-bound) for the object copy.
- The governed pre-push hook runs in the private build mode (#3372). The
  broker's hook-symlink directory is a read-only input of that run, and a
  covered-input path under `/tmp` or `/dev/shm` selects the deny-all fallback
  (the covered-input rule is unchanged). It is now created beneath the user's
  runtime directory, then the user's cache directory, and only then the system
  temporary directory. **Residual:** a host with neither a usable runtime nor
  cache directory outside the temporary roots keeps the fallback and says so in
  the mode line. Nothing the host reads after the hook returns exists only in a
  private mount: the verdict is the exit status and the captured output, the
  staging repository lives in the state directory, and the run's managed scratch
  is created and removed by the host.
- A newt-core built without its `confine` feature (#3160) has none of these
  brokers and none of their checks: no push, PR-create, gh read, fetch or
  commit broker, and no preflight refusal, data-loss confirmation or
  network-read prompt in `run_command`. With OCAP on, the existing no-broker
  refusal still stops a `git commit` that the lexical check or the shell
  inspector names. Commands that reach the shell boundary with OCAP on are
  refused with `ExecOutcome::Unavailable`: no user command and no backend,
  no permission prompt or grant, no scratch allocation. The specialized
  build-shell path is also compiled only with `confine`. Earlier routed
  built-ins and native operations retain their own boundaries. With OCAP
  off, the existing broker, lease and exec-floor checks still decide whether
  the host route may run; otherwise the same shell refusal applies.
  Full-access alone does not authorize host execution. The shell's documented
  advisory fallback in builds with `confine` is unchanged. The selected core
  closure contains no agent-bridle-core, agent-bridle-tool-shell or the agent-bridle
  facade without `confine`; small leaf crates may be shared. Repository consumers
  still take core defaults, so this is not a backend-free binary. See
  [confine-off-build](#confine-off-build).

### governed-push-macos-copy-fence-path-bound

- **Invariant** — The local object copy reads only from the directory
  objects held during planning.
- **Residual** — On macOS, Seatbelt admits paths. A writer with access to a
  read root's parent can replace that directory between
  `HeldRoots::verify_identities` and profile application. The confined fetch
  can then read beneath the replacement. Linux binds the read fence to the
  held descriptors through `agent_bridle::HeldReadRoot`.
- **Disabled while open** — A mismatch detected during admission stops
  the copy. Network access is disabled throughout the local transfer.
- **Compensating controls** — The copy selects the approved commit ID.
  Git checks that commit and its connectivity in isolated staging after
  removing alternates. The separate publication client uses the same ID.
  Remote deletion has no local object copy.
- **Closure criterion** — A macOS test replaces a root after its final
  identity check and proves the copy cannot read the replacement.
- **Ratchet guard** — `replaced_canonical_root_refuses_the_planning_read_and_the_copy`
  covers a swap before admission. The later swap is exercised on Linux by
  `a_root_swapped_after_verification_is_outside_the_fd_bound_fence`.
- **Status:** OPEN on macOS.

### Interactive push and PR review

The [interactive publication workflow](../guide/publishing.md) requires a
one-time choice for each non-dry-run push and each PR creation, including
when the network destination is already allowed. The push choice follows a
successful confined hook and names the pinned commit. PR creation reviews
the exact branch names and PR text sent to GitHub. The remote head of that
branch can change between approval and creation. Neither choice writes a
grant. Headless callers retain the existing capability checks.

The push preview can use the isolated GitHub read client for one advisory
lookup when `gh` and both GitHub hosts are already allowed. The client
asks for up to ten PRs by branch name with a five-second limit. The prompt
shows only validated PR numbers, states and whether the head commit
matches. Fork results and free-form text are excluded. A missing grant,
lookup error or timeout leaves the history explicitly unverified.

Remote deletion requires an interactive decision even under unrestricted
network grants. The only target is the checked-out branch on the literal
GitHub `origin`. Newt supplies the pre-push hook with Git's deletion marker,
a zero object ID and the expected remote ref and commit. The staging client
checks the live default and ref with `ls-remote --symref`. A missing,
ambiguous, default or changed target cannot proceed. After a separate
one-time approval, Newt constructs the empty-source refspec and an exact
expected-value lease. The caller cannot supply a lease or force flag.
The staging client verifies absence before issuing the deletion receipt
and retiring matching push evidence. No workspace objects are uploaded.

On macOS the pre-push hook needs only a line of ref data. Newt reads the
tracking ref under the held read roots and pipes the line to the trusted
Git executable inside the offline Build worker. Git selects the repository
hook. This path opens no callback socket and grants no signing authority.
Native commits still require authenticated sender attribution. Both local
object copies, including the copy into push staging, require deny-all
network enforcement and file-only Git transport. Only the separate trusted
client can contact the remote.

For approved github.com reads with an active login and no inline token,
the host runs a fixed `gh auth token --hostname=github.com` with the trusted
configuration. Only the selected credential reaches the isolated read client.
The restricted HTTP transport, private configuration and host checks still
apply. A failed credential lookup stops the read without returning diagnostics.

### Governed squash merge (#3377)

The host broker accepts only standalone `gh pr merge <number>` from the task
worktree. It binds the literal GitHub `origin` and session-owned create receipt
to the successful push captured at creation; model text and local refs confer
no merge authority. It uses the create broker’s trusted executable and private
staging configuration, not a session read grant or a session token. It requires
network authority for GitHub and its API. Only a bounded, fixed read-only
GraphQL preflight runs before consent. Draft, queue-enabled, non-clean,
non-mergeable, and incomplete check rollups refuse. Diagnostics are discarded.

The operator sees the PR, head, and check summary and may allow once or deny.
Only an explicit allow spends one direct `mergePullRequest` mutation using
`SQUASH` and `expectedHeadOid`. No auto-merge, queue, admin, or branch deletion
is requested. The result goes to the report and claim ledger only when the
structured success includes the merged commit. The forge enforces the pinned
head at the mutation. **Residual:** GitHub does not make the observed check
results or branch configuration a precondition of that mutation. They may
change between preflight and mutation even with the same head, including when
the trusted operator account can bypass branch rules. The broker checks them
itself before the prompt; it does not turn those privileges into a standing
grant or claim atomic check enforcement. After an ambiguous failure or timeout,
inspect the PR before retrying; an in-flight forge mutation may have landed.

### Governed GitHub issue creation

A standalone `gh issue create --title '<title>' --body '<body>'` can publish
to the literal GitHub `origin` of the workspace root or its active task
worktree. `--repo` only asserts that destination. Newt presents the repository,
title, and body for one-time operator approval before reading the trusted
GitHub credential. The broker makes one direct HTTPS POST to GitHub's issue
endpoint with redirects and transport retries disabled. It returns the issue
number and URL only after validating a creation receipt for that repository.
If the response is lost or invalid, check GitHub before retrying.

### Native commit cancellation: lease shutdown is not tree completion (#2686)

**Open residual, operator-accepted 2026-10-04; completion contract tracked
upstream as Gilamonster-Foundation/agent-bridle#420.** Cancelled native commit recovery now retains its
owned identity and guard through the shell execution lease. It records an orphan
candidate and reattaches HEAD after the owner's shutdown path; cancellation
never authorizes publication of the branch ref.

The shell supervisor kills the process group and direct child only.
agent-bridle-tool-shell's `kill_child_tree` (`src/lib.rs`) does not reach
descendants that leave the group; `OwnedWorker::terminate` (`src/brush_shell.rs`)
waits a bounded time for the direct child, and `OwnedWorker`'s `Drop` reports a
persistent teardown failure on stderr and releases the owner anyway. A descendant that leaves the
process group can survive cancellation and write repository state after
recovery. Lease release is not an acknowledgement that every descendant exited.

The deterministic native Git regression blocks an actual broker hook callback,
cancels its waiter, and proves HEAD stays detached until that shutdown path is
released. It does not close the escaped-descendant residual. Closure requires an
upstream completion contract covering all admitted descendants, explicit cleanup
failure handling, and live-dispatch tests proving no writes after recovery.

A separate remaining read limitation: `git_hardening::hardened_git_common`
reacquires `common_dir` by pathname when spawning Git queries. These are not
queries through the held object-database descriptor; identity verification does
not close that check-to-use window. Native ref/HEAD writes remain descriptor-
bound. Resolving a candidate as a commit object proves neither process shutdown
nor durability, and is not strict full-OID validation.

### Shepherd workflow script: a confined child that talks to its host (#3409)

**Open residuals, behind a switch that is off by default
(`NEWT_SHEPHERD_RUNNER=script`).** The shepherd can run a step through a
bundled Python script. `ConstrainedExecutor::spawn_piped`
(`newt-core/src/confined_exec/executor.rs`) starts the host-fixed
`python3 -I -B -X utf8 -c <script>` with `fs_write` none, `net` none,
`exec` python3 only, and `fs_read` the interpreter's prefix. It uses
`DenyDirect` and pipes stdio to the host. It is minted as `BrokerMediated`:
fs and net need `Kernel` and refuse when they cannot have it, and exec
accepts `Interceptor`. That is the same exec relaxation as
`native-git-broker-exec-floor`. Under Landlock, the scalar `AgentInfluenced`
floor refuses every spawn. The script holds no authority of its own: every effect
(brief, grant, gate, check, landing, trial line) is computed by the host. The
host's refusals of an out-of-order request handle a bug in the bundled script
fail-closed; they are not the boundary against a hostile one, which is the
confinement. Sequencing rules for a supplied script belong to its approval.
`the_script_cannot_write_connect_or_send` proves on Linux and
macOS that a file write, a TCP connect and a datagram sent on an AF_INET6
socket all fail. Under Seatbelt the script can create a network socket but
cannot connect or send on it. The runner runs on Linux and macOS; elsewhere
the switch refuses with a reason. On macOS the Xcode `python3` shim is never run: the
host runs the `python3` in the selected developer tool directory
(`developer_tool_directory`), or refuses, and a framework launcher's
`Python.app` binary is admitted beside it (`exec_grant_companions`), reading
only its framework prefix (#3545). The `BrokerMediated`
floor is accepted for the bundled script only.

Three residuals remain before an operator- or model-supplied script may run:

- **Abstract AF_UNIX sockets.** `DenyDirect` leaves AF_UNIX open. A socket
  with no path is outside the fs fence
  (Gilamonster-Foundation/agent-bridle#548). Measured for #3545: on Linux
  the script can also connect to a pathname socket outside its `fs_read`;
  under Seatbelt on macOS that connect is denied.
- **No tree kill.** `ConfinedTokioChild` kills and reaps the direct child
  only. A descendant that leaves its group survives
  (Gilamonster-Foundation/agent-bridle#549; same contract as #420 there).
- **The exec floor.** `BrokerMediated` is honest only while the argv and
  the script are host-fixed. A supplied script is `AgentInfluenced`, and its
  exec floor must be decided again before one runs.

### Read-only user tools (#2955)

The operator enables these separately with `NEWT_USER_TOOLS`. The trusted
bootstrap runs under `ConstrainedExecutor` with a host-fixed interpreter
and argv. The operator may choose isolated Python or a restricted set of
Brush built-ins in the CLI. Runtime proposals are Python only. Bridle must enforce the requested read roots, empty writes and
empty network in the kernel. The initial interpreter launch uses
`BrokerMediated`. On Linux the bootstrap installs an additional kernel
allow-list from `newt_policy::tool_filter` **before reading tool bytes**.
It permits read-only opens, memory management, basic runtime calls and
piped I/O. It admits no further program execution, process creation or
sockets, including local sockets. The bootstrap sets memory, file descriptor
and CPU limits first. A missing policy, unsupported target or failed
installation stops the run. No other shell or script inherits this provision.

The operator owns installed sources. A runtime source requires a separate
reviewer and a typed affirmative verdict. Review is a workflow decision.
The host enforces the same resource limits for both interpreters.
A member cannot add a grant, run its reviewer's tools or delegate again.

Keep the feature off on targets without both enforcement layers. The
`kernel_floor_is_in_force_before_user_code` test grounds the distinction
between requested reads and undeclared files and checks the child-process
and local-socket restrictions. Review any new interpreter or syscall
against that contract.

## 5. How to use this (for the practical-caveat moments)

When you must cut a corner to get function:
1. **Name it here** as a deviation (don't let it be silent).
2. State **what it disables** (the dangerous capability that goes fail-closed) — that *is*
   the bound; the function you keep is bounded-safe.
3. Wire the **ratchet guard** so the bound is enforced by the system, not by memory.
4. Write the **closure criterion** as a runtime check.
5. `ocap-check` then holds the line; closing the deviation later is a single ratchet click
   that unlocks the capability — convergence back to the proper OCAP vision, by construction.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:42 EST | Date: 2026-12-26
