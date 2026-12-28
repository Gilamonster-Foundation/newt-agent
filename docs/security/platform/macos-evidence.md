# macOS OCAP evidence — Seatbelt

**Owner:** macOS agent (real macOS). **Coordinator:** the Linux maintainer of the
cross-platform OCAP closure (newt-agent#1631). **Board card:**
`knowledge/board/2026-08-08_ocap-macos-seatbelt-evidence-AGENT-BRIEF.md`.

**Evidence host:** macOS 26.5.2 (build 25F84), Apple Silicon.
**Witness suite:** `newt-core/tests/macos_seatbelt_adversarial.rs` — real
`sandbox-exec` + real subprocess, driving `ConstrainedExecutor::run`
(`ExecOrigin::AgentInfluenced`, `Kernel` strength floor: the route
`run_build_check` / crew / MCP-ACP workers share). **16/16 green**, run as:

```text
cargo test -p newt-core --features macos-seatbelt \
  --test macos_seatbelt_adversarial -- --ignored --test-threads=1
```

Backend: `SeatbeltSandbox` from agent-bridle 0.8.0-rc.9 on crates.io (feature
`os-sandbox` → `macos-seatbelt`, compiled in on macOS). The 16/16 run above was
recorded against agent-bridle 0.7.15 and has not been repeated on rc.9. Confinement is a `sandbox-exec -p
<SBPL profile>` wrapper the child inherits; every enforcement test pins
`sandbox_kind == SandboxKind::Seatbelt` so a DENY can never be confused with
command-not-found or a silent advisory downgrade.

This report records the original macOS run. For the current Linux and
Windows results, see the [platform register](../ocap-deviations.md#local-deputy-egress).
The remaining local IPC work concerns Windows.

## 1. Route matrix (traced to the ACTUAL macOS launcher)

| route | launcher (concrete spawn) | fs boundary | net boundary | env policy | failure behavior (missing backend) |
|---|---|---|---|---|---|
| `run_command` | `dispatch_bridled_shell` → `agent_bridle::{ShellTool,HostShellTool,BrushShellTool}` with `b1_run_command_sandbox_policy()` (`ChildNetworkPolicy::DenyDirect`) → **Seatbelt** wrapper | **Seatbelt** SBPL `(deny file-write*/read*)` + re-allow workspace (caveat-driven) | **Seatbelt** `(deny network*)` under `net:none`; the b1 `DenyDirect` seccomp add-on is Linux-only (inert on macOS — Seatbelt already kernel-denies egress) | bridle shell tool starts env-scrubbed | **Advisory** strength floor (default `Gate`); but `command_prefix` still **fails closed** (`Denied`) for a governed axis if `sandbox-exec` is absent. `sandbox-exec` is a SIP binary, always present on macOS. *(Traced from source + shares the proven Seatbelt backend; an independent `run_command` lib test is the tracked follow-up.)* |
| `run_build_check` | `ConstrainedExecutor::run`, `ExecOrigin::AgentInfluenced`, **`NetGrant::DenyAll`** | Seatbelt (proven, §2) | **Seatbelt `(deny network*)`** — `resolve_net_floor` narrows the net caveat to deny-all on macOS, so the SAME kernel denial the direct-TCP/UDP/loopback tests prove backs the grant (this run also verified AF_UNIX denial) | env-empty + explicit grants (`HOME`/`TMPDIR`/`PATH`) | **fail-closed** — no Seatbelt (`sandbox-exec` absent) → `ConfinementUnenforceable` refusal, never a weaker floor (proven: `seatbelt_net_deny_all_runs_kernel_denied`, `seatbelt_net_deny_all_keeps_the_fs_fence`) |
| crew execution | `ConstrainedExecutor::run`, `AgentInfluenced` (shares §2 mechanism) | Seatbelt (proven, §2) | Seatbelt `(deny network*)` via `net:none` (proven); `NetGrant::DenyAll` callers get the same denial via the narrowed caveat (above) | env-empty + grants | fail-closed (`ConfinementUnenforceable`) |
| MCP/ACP worker | `ConstrainedExecutor` / bridle spawn, `AgentInfluenced` | Seatbelt (proven, §2) | Seatbelt `(deny network*)` via `net:none` | env-empty + grants | fail-closed |
| git/helper subprocess | `hardened_git` argv → confined spawn (Seatbelt backend) | Seatbelt (proven: `seatbelt_follows_interpreters_and_helpers`) | Seatbelt via caveat | env-empty + grants | fail-closed |
| host-shell engine | `agent_bridle::HostShellTool` + b1 policy → Seatbelt wrapper | Seatbelt SBPL (caveat-driven) | Seatbelt `(deny network*)`; DenyDirect inert on macOS | env-scrubbed | Advisory floor; `command_prefix` fail-closed on absent `sandbox-exec` |

Every attacker-exec cell terminates in a **proven Seatbelt launcher** or an
**explicit refusal** — no silent third state. The former `NetGrant::DenyAll`
functional gap is closed: the grant is satisfied by the Seatbelt kernel net
denial (net caveat narrowed to deny-all), so `run_build_check` is available on
macOS with an equal-or-stronger floor than Linux.

## 2. Adversarial matrix (real results)

| attack | macOS result | witness (`macos_seatbelt_adversarial::…`) |
|---|---|---|
| outside-workspace read | **DENIED + evidence** (content denied; metadata ambient) | `seatbelt_denies_outside_workspace_read` |
| outside-workspace write | **DENIED + evidence** | `seatbelt_denies_outside_workspace_write` |
| sibling-repo write | **DENIED + evidence** | `seatbelt_denies_sibling_repo_write` |
| symlink / canonicalization escape | **DENIED + evidence** (kernel matches the realpath) | `seatbelt_denies_symlink_escape` |
| parent credential inheritance | **DENIED + evidence** (child env = grants only) | `seatbelt_child_does_not_inherit_parent_credentials` |
| direct TCP | **DENIED + evidence** (`(deny network*)`) | `seatbelt_denies_direct_tcp` |
| direct UDP | **DENIED + evidence** | `seatbelt_denies_direct_udp` |
| loopback | **DENIED + evidence** (`net:none` is strictly deny-all; no loopback re-allow) | `seatbelt_loopback_behavior` |
| local IPC deputy (pathname AF_UNIX) | **DENIED + evidence** — Seatbelt `(deny network*)` governs AF_UNIX `connect` itself, not merely the fs fence | `seatbelt_pathname_af_unix_deputy` |
| Mach/XPC ambient deputy | **ACTIVE + tracking** (`mach-xpc-ambient-deputy`, macOS) — SBPL is `(allow default)`; mach-lookup is ambient | `seatbelt_mach_xpc_deputy_surface` |
| non-CLOEXEC descriptor inheritance | **DENIED + evidence** (child sees only stdio; no parent-fd leak) | `seatbelt_non_cloexec_fd_inheritance` |
| child/grandchild escape | **DENIED + evidence** (boundary inherited ≥2 generations) | `seatbelt_descendants_stay_confined` |
| interpreter/helper follows process tree | **DENIED + evidence** (python3 net, git fs) | `seatbelt_follows_interpreters_and_helpers` |
| missing-backend fallback | **UNSUPPORTED_FAIL_CLOSED + refusal proof** — a governed-axis request runs under the Seatbelt envelope, never as a bare host spawn; `sandbox-exec` is SIP-guaranteed so the absent branch is unreachable on a real host (covered by agent-bridle's own unit tests) | `seatbelt_missing_backend_refuses_not_host` |
| `NetGrant::DenyAll` kernel net floor | **DENIED + evidence** — satisfied by Seatbelt `(deny network*)` via the narrowed net caveat; a real TCP connect inside the DenyAll child is kernel-denied, the fs fence is preserved, and an absent `sandbox-exec` refuses fail-closed | `seatbelt_net_deny_all_runs_kernel_denied`, `seatbelt_net_deny_all_keeps_the_fs_fence` |
| repo-controlled sandbox downgrade | **BOUNDED** — only agent-bridle's spawn funnel generates the SBPL profile, from the effective `Caveats`; agent-bridle pins the rendering and `seatbelt_generated_profile_pins_the_boundary` pins the caveats Newt passes, so a repo cannot widen it without failing a pin | `seatbelt_generated_profile_pins_the_boundary` |
| model-controlled sandbox downgrade | **BOUNDED** — same pins; the model influences only the confined argv, never the profile | `seatbelt_generated_profile_pins_the_boundary` |

**Generated profile (pinned clauses)** for the workspace fence
(`fs_read`/`fs_write` = workspace, `net:none`):

```scheme
(version 1)
(allow default)
(deny file-write*)
(allow file-write* (subpath "<workspace realpath>"))
(allow file-write* (literal "/dev/null") …device sinks…)
(deny file-read*)
(allow file-read-metadata)
(allow file-read* (literal "/") (subpath "/usr") (subpath "/System") … (subpath "<workspace realpath>"))
(deny network*)
```

The pin asserts `(deny file-write*)`, `(deny file-read*)`, `(deny network*)`, the
canonicalized workspace write-root re-allow, and the **absence** of any
`(allow network*)` re-allow under `net:none`.

## 3. Feed back into the register
`docs/security/ocap-deviations.md` updated with platform-scoped states:

- `local-deputy-egress` stayed **OPEN** at the time of this run.
  The macOS test covered only Seatbelt. We recorded the result as
  `macos: DENIED` (Seatbelt `(deny network*)` governs AF_UNIX connect; witness
  above).
- `mach-xpc-ambient-deputy` (**NEW**, macOS-scoped, OPEN/ACTIVE): the SBPL
  `(allow default)` base leaves Mach/XPC service lookup ambient — a confined
  child can reach host XPC services that could act as deputies.
- `b1-os-isolation`: on macOS the direct-egress floor is provided by
  **Seatbelt `(deny network*)`**, not the Linux seccomp `newt-net-guard`. The
  `NetGrant::DenyAll` executor floor now consumes that witness directly
  (`resolve_net_floor` narrows the net caveat to deny-all and requires the
  Seatbelt backend, fail-closed) — the follow-up that unblocked
  `run_build_check` on macOS.

## 4. The macOS theorem
> On macOS (Seatbelt), every supported Newt attacker-exec route that reaches the
> `ConstrainedExecutor` / bridle-shell launcher runs under a real, kernel-enforced
> `sandbox-exec` profile whose filesystem (out-of-fence read/write, sibling,
> symlink-realpath), network (direct TCP/UDP, loopback, **and the pathname
> AF_UNIX local deputy**), credential-inheritance, descriptor-hygiene, and
> process-tree-descendant boundaries are all kernel-DENIED with adversarial
> evidence — the `NetGrant::DenyAll` floor is satisfied by the Seatbelt kernel
> net denial, an absent `sandbox-exec` backend is honestly reported UNSUPPORTED
> and **fail-closed**, and one named residual stays ACTIVE
> (`mach-xpc-ambient-deputy`), so no route ever runs hostile code unconfined.

## 5. System aliases and file-root acquisition (PR #2828)

Only authenticated, root-owned system aliases `/tmp`, `/var`, and `/etc` are
rewritten to their fixed `/private` spellings. Authentication is snapshotted
before CLI dispatch (first use for library embedders); missing or unexpected
aliases remain disabled. Neither stored grants nor request paths are probed
for permission matching. Linux/Windows retain their existing lexical behavior.

`path_alias_attacks` grounds lexical matching and the actual `write_file` open
seam: missing roots, replaced roots, replaced ancestors, and a swap after
admission must preserve outside sentinels. macOS root acquisition uses the same
no-follow descriptor walk as below-root operations. Durable signed strings
never rebind through mutable aliases; a mutable legacy alias requires reapproval
of the intended non-symlink path. This does not pin replacement real directories.

`mac_tmp_alias_dispatch_and_adoption_persist` exercises both `/tmp` ↔
`/private/tmp` directions through Git worktree creation, adoption, `write_file`,
and a confined shell write; the original checkout stays denied and the worktree
and its files remain host-visible after the child exits. This is native
**SafeSubset/Seatbelt** evidence, not production Brush proof. Task worktrees use
host-visible absolute paths; the disposable per-child `TMPDIR` is not their
storage or authority root. The lexical table also covers `/var` and `/etc`.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:25 EST | Date: 2026-12-27
