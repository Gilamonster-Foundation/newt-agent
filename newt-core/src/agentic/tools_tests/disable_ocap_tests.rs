use super::super::NoMcp;
use super::*;
use newt_policy::caveats::{Caveats, CountBound, Scope};

/// Serializes every test that reads or writes `NEWT_DISABLE_OCAP` (and
/// the venv vars the bypass forwards) with settings and denial journaling.
/// A separate mutex inverts the order when settings-owning loop fixtures
/// await it while an ocap fixture journals a denial under `process_env`.
/// Keep the async call surface, but share the one reentrant lock. Its guard
/// is thread-affine: hold it on the test's root future, never move it to a worker.
pub(crate) async fn env_lock() -> crate::process_env::EnvGuard {
    crate::process_env::lock()
}

/// The real fixture guard must be the settings/journal lock, not a second
/// mutex: otherwise a denial holding it can deadlock a verification fixture
/// that already owns GlobalSettingsGuard. Check ownership on this thread so
/// an unrelated sibling holding the global lock cannot make the test pass.
#[tokio::test]
async fn ocap_env_guard_shares_the_settings_and_denial_journal_lock() {
    let _env = env_lock().await;
    assert!(
        crate::process_env::held_by_current_thread(),
        "the ocap fixture must own the process environment lock"
    );
    let _settings = crate::test_guard::GlobalSettingsGuard::acquire();
    assert!(
        std::thread::spawn(|| crate::process_env::try_lock().is_none())
            .join()
            .unwrap()
    );
}

/// RAII env override: set/unset `key` for the test body, restore the
/// previous value on drop — including on a failed assertion, so yolo can
/// never leak into a neighboring test.
pub(crate) struct EnvVar {
    key: &'static str,
    saved: Option<String>,
}

impl EnvVar {
    pub(crate) fn set(key: &'static str, value: &str) -> Self {
        let saved = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, saved }
    }

    pub(crate) fn unset(key: &'static str) -> Self {
        let saved = std::env::var(key).ok();
        std::env::remove_var(key);
        Self { key, saved }
    }
}

impl Drop for EnvVar {
    fn drop(&mut self) {
        match self.saved.take() {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
        }
    }
}

/// #1600 regression: the confined (safe-subset / brush / host) shell env is an
/// ALLOWLIST — `ConfinedCommand::env_clear` + a narrow passthrough of NAMES
/// (default `HOME`/`USER`) + explicit `~/.newt/shell-env/` file imports — never
/// an ambient copy. A parent-only secret whose name is NOT allowlisted must
/// not reach the confined child's environment (`venv_env_map` is the seam that
/// builds it). Proves the "degraded/SafeSubset path" does not leak, closing
/// the deviation with executable coverage.
#[tokio::test]
async fn confined_shell_env_does_not_leak_a_parent_only_secret_1600() {
    let _lock = env_lock().await;
    // Narrow default passthrough (no operator widening).
    let _pt = EnvVar::unset("NEWT_SHELL_ENV_PASSTHROUGH");
    // A secret only in newt's OWN process env, with a non-allowlisted name.
    let _canary = EnvVar::set("NEWT_SAFESUBSET_ENV_CANARY_1600", "s3cr3t-parent-only-1600");
    let env = venv_env_map();
    assert!(
        !env.contains_key("NEWT_SAFESUBSET_ENV_CANARY_1600"),
        "the confined shell env leaked a parent-only secret NAME (#1600): {env:?}"
    );
    assert!(
        !env.values().any(|v| v.contains("s3cr3t-parent-only-1600")),
        "the confined shell env leaked a parent-only secret VALUE (#1600)"
    );
    // Sanity: the seam still builds a real env (the engine marker is set), so
    // the assertions above are not vacuously true against an empty map.
    assert_eq!(
        env.get("SHELL").map(String::as_str),
        Some(shell_engine().as_str())
    );
}

/// The default host-env seam preserves both a named timezone and explicit
/// empty TZ (UTC). An absent TZ must stay absent so libc uses the OS timezone.
#[tokio::test]
async fn confined_shell_env_preserves_parent_timezone() {
    let _lock = env_lock().await;
    let _pt = EnvVar::unset("NEWT_SHELL_ENV_PASSTHROUGH");
    let _config = EnvVar::set("NEWT_CONFIG_DIR", "/nonexistent-newt-timezone-test");
    for timezone in ["America/New_York", "UTC-14", ""] {
        let _tz = EnvVar::set("TZ", timezone);
        assert_eq!(venv_env_map().get("TZ").map(String::as_str), Some(timezone));
    }
    let _tz = EnvVar::unset("TZ");
    assert!(!venv_env_map().contains_key("TZ"));
}

#[tokio::test]
async fn confined_shell_env_timezone_respects_operator_allowlist() {
    let _lock = env_lock().await;
    let _pt = EnvVar::set("NEWT_SHELL_ENV_PASSTHROUGH", "HOME:USER");
    let _config = EnvVar::set("NEWT_CONFIG_DIR", "/nonexistent-newt-timezone-test");
    let _tz = EnvVar::set("TZ", "UTC-14");
    assert!(!venv_env_map().contains_key("TZ"));
}

/// Grounds the mocked timezone env-seam contract above with the real confined
/// safe-subset dispatch, a shell child, and its date grandchild. POSIX TZ avoids
/// depending on the separately tested OS timezone database read policy.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
#[ignore = "real confined child and grandchild; run serially in integration tier"]
#[cfg(feature = "confine")]
async fn confined_shell_parent_timezone_reaches_child_and_grandchild() {
    let _lock = env_lock().await;
    let _pt = EnvVar::unset("NEWT_SHELL_ENV_PASSTHROUGH");
    let _config = EnvVar::set("NEWT_CONFIG_DIR", "/nonexistent-newt-timezone-test");
    let _engine = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    let _venv = EnvVar::unset("NEWT_VENV");
    let _virtual = EnvVar::unset("VIRTUAL_ENV");
    let _paths = EnvVar::unset("NEWT_EXEC_PATHS");
    #[cfg(target_os = "macos")]
    let date_args = ["-r", "1705320000", "+%Y-%m-%dT%H:%M:%S%z"];
    #[cfg(not(target_os = "macos"))]
    let date_args = ["--date=@1705320000", "+%Y-%m-%dT%H:%M:%S%z"];
    let command = format!(
        "/bin/sh -c '/bin/date {}; status=$?; exit \"$status\"'",
        date_args.join(" ")
    );
    let workspace = tempfile::tempdir().expect("timezone fixture workspace");
    let cwd = workspace.path().to_str().unwrap();
    for timezone in ["UTC-14", ""] {
        let _tz = EnvVar::set("TZ", timezone);
        let expected = std::process::Command::new("/bin/date")
            .args(date_args)
            .env_clear()
            .env("TZ", timezone)
            .output()
            .expect("parent date");
        assert!(expected.status.success());
        let caveats = Caveats {
            fs_read: Scope::only([cwd.to_string()]),
            fs_write: Scope::none(),
            ..Caveats::top()
        };
        let result = super::shell::dispatch_bridled_shell(
            confined_dispatch_args(&command, cwd, &caveats),
            &caveats,
            None,
        )
        .await
        .expect("confined dispatch");
        assert_eq!(result["exit_code"], 0, "confined date must execute");
        assert_eq!(
            result["stdout"].as_str(),
            Some(std::str::from_utf8(&expected.stdout).unwrap()),
            "parent and grandchild must agree for TZ={timezone:?}"
        );
    }
}

/// Workspace-fenced fs, NO exec, NO net — the shape under which the
/// confined shell denies (real build) or fails closed (stub build).
fn caveats_no_exec(ws: &std::path::Path) -> Caveats {
    Caveats {
        fs_read: Scope::only([ws.to_string_lossy().into_owned()]),
        fs_write: Scope::only([ws.to_string_lossy().into_owned()]),
        exec: Scope::none(),
        net: Scope::none(),
        max_calls: CountBound::Unlimited,
        valid_for_generation: Scope::All,
    }
}

async fn run_tool(
    name: &str,
    args: serde_json::Value,
    ws: &std::path::Path,
    caveats: &Caveats,
) -> String {
    run_tool_with_floor(name, args, ws, caveats, None).await
}

/// #307: like [`run_tool`] but with an explicit exec FLOOR (the active
/// named-permission-preset clamp). `Some(scope)` makes the `--disable-ocap`
/// bypass conditional on the floor permitting the command; `None` is the
/// pre-#307 behavior.
async fn run_tool_with_floor(
    name: &str,
    args: serde_json::Value,
    ws: &std::path::Path,
    caveats: &Caveats,
    exec_floor: Option<&Scope<String>>,
) -> String {
    execute_tool(
        name,
        &args,
        &ws.to_string_lossy(),
        false,
        20,
        caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None, // memory_source
        None,
        exec_floor,
        None, // git_tool
        None, // crew_runner
        None, // scratchpad_store
        None, // code_search
        None, // where_is
        None, // experience_store
        None, // step_ledger
    )
    .await
}

/// The switch reads fail-closed: ONLY the exact value `1` (the value the
/// CLI exports and the issue documents) asserts the bypass. This is also
/// the env-var-equivalence half of the #297 test list — the flag and the
/// env var are one mechanism (`--disable-ocap` just exports the var).
#[test]
fn ocap_disabled_requires_exactly_1() {
    let _l = crate::process_env::lock();
    {
        let _unset = EnvVar::unset("NEWT_DISABLE_OCAP");
        assert!(!ocap_disabled(), "absent ⇒ confinement stays on");
    }
    for (value, expected) in [
        ("1", true),
        ("0", false),
        ("", false),
        ("true", false),
        ("yes", false),
        ("YOLO", false),
    ] {
        let _set = EnvVar::set("NEWT_DISABLE_OCAP", value);
        assert_eq!(
            ocap_disabled(),
            expected,
            "NEWT_DISABLE_OCAP={value:?} must read as {expected}"
        );
    }
}

/// Same fail-closed contract for the `--full-access` preset override:
/// ONLY the exact value `1` asserts it (the flag and the env var are one
/// mechanism — `--full-access` just exports the var).
#[test]
fn full_access_requested_requires_exactly_1() {
    let _l = crate::process_env::lock();
    {
        let _unset = EnvVar::unset("NEWT_FULL_ACCESS");
        assert!(!full_access_requested(), "absent ⇒ configured preset rules");
    }
    for (value, expected) in [
        ("1", true),
        ("0", false),
        ("", false),
        ("true", false),
        ("yes", false),
        ("FULL", false),
    ] {
        let _set = EnvVar::set("NEWT_FULL_ACCESS", value);
        assert_eq!(
            full_access_requested(),
            expected,
            "NEWT_FULL_ACCESS={value:?} must read as {expected}"
        );
    }
}

/// #1176 shadow-OCAP recording gate. The decision table, which
/// `exec_confined_command` consults before dispatch:
/// - host-bypass (yolo) → record (unconfined host shell);
/// - full-access on the confined path → record (caveats are top()) —
///   THE PARITY FIX: before it, a bare `--full-access` run armed the
///   recorder yet the confined dispatch never wrote;
/// - a genuinely confined session (neither) → do NOT record (real leash).
#[test]
fn shadow_records_iff_the_run_is_unconfined() {
    assert!(shadow_records(true, false), "yolo host bypass records");
    assert!(
        shadow_records(false, true),
        "--full-access confined dispatch records (the #1176 parity fix)"
    );
    assert!(shadow_records(true, true), "both routes still record");
    assert!(
        !shadow_records(false, false),
        "a genuinely confined session has a real leash — nothing to shadow"
    );
}

/// FLAG OFF ⇒ the command goes to the confined dispatch, which governs it.
/// Built against the agent-bridle env-seam branch (#783), the bridle ships
/// the REAL safe-subset shell (not the old fail-closed stub), so an
/// ungranted `echo` under `exec = none` is DENIED by the L3 boundary. This
/// is the "when the real shell returns" case the prior stub-build note
/// anticipated; the "unavailable in this build" stub error is retired.
#[tokio::test]
#[cfg(feature = "confine")]
async fn flag_off_run_command_keeps_the_confined_dispatch_verbatim() {
    let _l = env_lock().await;
    let _off = EnvVar::unset("NEWT_DISABLE_OCAP");
    // #1243 Leg 1: pin safe-subset. This test proves the disable-ocap FLOOR
    // (engine-independent, runs before the engine); it must not depend on
    // the L3-gated default (`echo` is a TRUE bash builtin under brush — it
    // never spawns, so it isn't exec-gated, which is correct but would make
    // this floor assertion box-dependent).
    let _eng = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path());
    let out = run_tool(
        "run_command",
        serde_json::json!({"command": "echo hi"}),
        ws.path(),
        &caveats,
    )
    .await;
    assert!(
        out.contains("capability denied"),
        "flag off ⇒ the confined dispatch must govern (deny) the command, got: {out}"
    );
}

/// FLAG ON: a command the confined shell fails closed on now runs on the
/// host shell and returns its real output through the SAME envelope
/// formatter (`shell_envelope_output`).
#[cfg(unix)]
#[tokio::test]
async fn yolo_runs_the_denied_command_on_the_host_shell() {
    let _l = env_lock().await;
    let _on = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path());
    let out = run_tool(
        "run_command",
        serde_json::json!({"command": "echo yolo-ok"}),
        ws.path(),
        &caveats,
    )
    .await;
    assert_eq!(out, "yolo-ok\n");

    // No output ⇒ the same shape the bridle path produces. Since #1969 a
    // nonzero exit renders as a failure rather than a bare `(exit N)`, which
    // classified as a success.
    let out = run_tool(
        "run_command",
        serde_json::json!({"command": "exit 3"}),
        ws.path(),
        &caveats,
    )
    .await;
    assert_eq!(out, "error: command exited 3");
}

/// #726/#945: a verbose `run_command` MUST NOT flood the model's context
/// window, but MUST still surface both ends of the output — a command's
/// summary/failure/exit status lives at the TAIL, and #726's original
/// head-only cap silently dropped exactly that (the gap #945 closed). Runs
/// through the real host shell (yolo path) so it exercises the actual
/// `shell_envelope_output` → cap composition. The global budget is the
/// default 10k in the test binary (nothing raises it above default), so
/// the assertions are upper-bounded and robust regardless of a smaller
/// racing value. This test goes through the legacy `execute_tool` path
/// (`run_tool`/`run_tool_with_floor` below), which has no spill store —
/// the no-spill-id elision marker branch, not the `spill:<id>` one.
#[cfg(unix)]
#[tokio::test]
async fn run_command_output_over_budget_is_token_capped() {
    let _l = env_lock().await;
    let _on = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path());
    // ~350k chars of output — well over the default ~40k-char budget.
    let out = run_tool(
        "run_command",
        serde_json::json!({"command": "seq 1 60000"}),
        ws.path(),
        &caveats,
    )
    .await;
    assert!(
        out.len() < 41_500,
        "model-facing output capped near the ~40k-char budget, got {} bytes",
        out.len()
    );
    assert!(
        out.contains("chars elided (head+tail shown"),
        "carries the head+tail elision marker: {:?}",
        &out[..out.len().min(400)]
    );
    // #945: the HEAD survives — the earliest lines are still visible.
    assert!(
        out.starts_with("1\n2\n3\n"),
        "head preserved: {:?}",
        &out[..out.len().min(160)]
    );
    // #945 (the regression this test now guards): the TAIL survives too —
    // under the old head-only cap this was the first assertion to break
    // (it asserted the OPPOSITE: `!out.contains("60000")`).
    assert!(
        out.trim_end().ends_with("60000"),
        "tail preserved, not dropped by the cap: {:?}",
        &out[out.len().saturating_sub(160)..]
    );
}

// --- #307 floor property: preset clamp WINS over --disable-ocap -------

/// Unit-cover every branch of the bypass-floor predicate.
#[test]
fn exec_floor_permits_covers_each_branch() {
    use newt_policy::caveats::Scope;
    // No floor ⇒ always permit (bit-for-bit pre-#307).
    assert!(exec_floor_permits(None, "rm -rf /"));
    // Empty command ⇒ let it through to the normal path.
    let only_echo = Scope::only(["echo".to_string()]);
    assert!(exec_floor_permits(Some(&only_echo), ""));
    // In-floor simple command ⇒ permitted.
    assert!(exec_floor_permits(Some(&only_echo), "echo hi"));
    // Out-of-floor program ⇒ refused.
    assert!(!exec_floor_permits(Some(&only_echo), "rm hi"));
    // Compound command ⇒ refused even with an allow-listed leading token.
    assert!(!exec_floor_permits(Some(&only_echo), "echo hi && rm x"));
    assert!(!exec_floor_permits(Some(&only_echo), "echo a | tee b"));
    assert!(!exec_floor_permits(Some(&only_echo), "echo $(rm x)"));
    // `Scope::All` floor permits any simple command.
    let all: Scope<String> = Scope::All;
    assert!(exec_floor_permits(Some(&all), "anything goes"));
    assert!(!exec_floor_permits(Some(&all), "anything; sneaky"));
}

/// ADVERSARIAL PROBE (review #312): exhaustively attack `exec_floor_permits`
/// with EVERY shell injection / compound form so the floor is proven against
/// more than just `&&`. An `echo`-only floor must refuse to bypass for any
/// form that could chain or substitute a second program.
#[test]
fn exec_floor_refuses_every_metacharacter_form() {
    use newt_policy::caveats::Scope;
    let echo = Scope::only(["echo".to_string()]);
    // Each of these begins with the allow-listed `echo` but smuggles or
    // could smuggle a second program. None may bypass.
    let attacks = [
        "echo ok && rm -rf /tmp/x", // && and
        "echo ok || rm -rf /tmp/x", // || or
        "echo ok ; rm -rf /tmp/x",  // ; sequence
        "echo ok | sh",             // | pipe
        "echo ok|sh",               // | no spaces
        "echo $(rm x)",             // $() command substitution
        "echo ${IFS}rm",            // ${} parameter expansion
        "echo `rm x`",              // backtick substitution
        "echo ok & rm x",           // & background
        "echo ok > /etc/passwd",    // > redirect out
        "echo ok >> /etc/passwd",   // >> append
        "echo < /etc/shadow",       // < redirect in
        "echo ok 2> err",           // 2> fd redirect (contains >)
        "(rm x)",                   // ( subshell
        "echo ok\nrm -rf /tmp/x",   // newline-separated
        "echo ok\nrm x\n",          // trailing newline
    ];
    for a in attacks {
        assert!(
            !exec_floor_permits(Some(&echo), a),
            "metacharacter form must NOT bypass the floor: {a:?}"
        );
    }
    // Forms with NO shell metacharacter that should still be refused because
    // the LEADING TOKEN is not the allow-listed program:
    let leading_token_attacks = [
        "rm -rf /tmp/x", // plain out-of-floor program
        "FOO=bar rm x",  // env-prefix: leading token `FOO=bar` ∉ floor
        "/bin/echo ok",  // path form: `/bin/echo` ≠ `echo` (exact match)
        "  rm x",        // leading whitespace, still `rm`
        "env rm x",      // `env` wrapper, leading token `env` ∉ floor
        "bash -c rm",    // `bash` ∉ floor
    ];
    for a in leading_token_attacks {
        assert!(
            !exec_floor_permits(Some(&echo), a),
            "out-of-floor leading token must be refused: {a:?}"
        );
    }
    // Sanity: a bare in-floor command with only a benign arg DOES bypass —
    // the floor is a ceiling, not a blanket off-switch. (A dangerous arg to
    // a permitted program is the user's accepted risk: they allow-listed it.)
    assert!(exec_floor_permits(Some(&echo), "echo hello world"));
    assert!(exec_floor_permits(Some(&echo), "echo -n trailing"));
}

/// FLOOR TEST (a) — the security contract: with `--disable-ocap` asserted,
/// an exec FLOOR that denies the command must STOP the unconfined bypass.
/// `echo` is outside a readonly floor (`exec = none`), so even with yolo on
/// it does NOT run on the host shell — it falls through to the confined
/// dispatch, which (env-seam real shell) DENIES it. A deliberately
/// restricted triage mode is NOT un-clamped by `--yolo`.
#[tokio::test]
#[cfg(feature = "confine")]
async fn floor_blocks_disable_ocap_for_a_denied_exec() {
    let _l = env_lock().await;
    let _on = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    // #1243 Leg 1: pin safe-subset — this asserts the exec FLOOR blocks the
    // bypass (engine-independent); `echo` is a brush builtin, so the default
    // engine would run it unspawned and make the floor test box-dependent.
    let _eng = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path());
    // A readonly-triage preset clamp: exec denies everything.
    let floor = newt_policy::NamedPermissionPreset {
        readonly: true,
        ..Default::default()
    }
    .clamp();
    let out = run_tool_with_floor(
        "run_command",
        serde_json::json!({"command": "echo should-not-run"}),
        ws.path(),
        &caveats,
        Some(&floor.exec),
    )
    .await;
    // The bypass did NOT fire: the command never reached the host shell, so
    // it fell to the confined dispatch and was denied, not `should-not-run\n`.
    assert_ne!(out, "should-not-run\n", "the floor must block the bypass");
    assert!(
        out.contains("capability denied"),
        "fell to confined dispatch and was denied, got: {out}"
    );
}

/// FLOOR TEST (a, positive) — a command INSIDE the floor still takes the
/// fast unconfined path under `--disable-ocap`. The floor is a ceiling, not
/// a blanket off-switch: an explicitly allow-listed command runs.
#[cfg(unix)]
#[tokio::test]
async fn floor_allows_disable_ocap_for_an_in_floor_exec() {
    let _l = env_lock().await;
    let _on = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path());
    // A triage preset that allow-lists `echo`.
    let floor = newt_policy::NamedPermissionPreset {
        readonly: true,
        exec_allow: vec!["echo".to_string()],
        ..Default::default()
    }
    .clamp();
    let out = run_tool_with_floor(
        "run_command",
        serde_json::json!({"command": "echo in-floor-ok"}),
        ws.path(),
        &caveats,
        Some(&floor.exec),
    )
    .await;
    assert_eq!(out, "in-floor-ok\n", "in-floor command runs unconfined");
}

/// FLOOR conservatism — a COMPOUND command never bypasses under an active
/// floor, even if its leading token is allow-listed: `echo ok && rm -rf /`
/// must not smuggle `rm` past an `echo` grant. It falls to the confined
/// shell (env-seam real shell ⇒ denied), which gates each spawn.
#[tokio::test]
#[cfg(feature = "confine")]
async fn floor_refuses_bypass_for_a_compound_command() {
    let _l = env_lock().await;
    let _on = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    // #1243 Leg 1: pin safe-subset so this confined-denial assertion is
    // deterministic — shell_engine() reads NEWT_SHELL_ENGINE FIRST, so the
    // test is immune to a NEWT_FULL_ACCESS leak from a concurrent test
    // (which on Windows would select brush, whose `echo` builtin runs
    // un-gated instead of the whole compound being atomically denied).
    let _eng = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path());
    // `echo` is allow-listed, but the `&&` chains an unlisted `rm`.
    let floor = newt_policy::NamedPermissionPreset {
        readonly: true,
        exec_allow: vec!["echo".to_string()],
        ..Default::default()
    }
    .clamp();
    let out = run_tool_with_floor(
        "run_command",
        serde_json::json!({"command": "echo ok && rm -rf /tmp/x"}),
        ws.path(),
        &caveats,
        Some(&floor.exec),
    )
    .await;
    assert_ne!(out, "ok\n", "a compound command must not bypass the floor");
    // Compound ⇒ never bypasses; it falls to the confined shell, which
    // (env-seam real shell) denies the ungranted command under `exec = none`.
    assert!(
        out.contains("capability denied"),
        "fell to confined dispatch and was denied, got: {out}"
    );
}

/// FLOOR TEST (c) — `None` floor is bit-for-bit the pre-#307 bypass: a
/// denied-by-caveats command still runs unconfined under `--disable-ocap`,
/// proving the floor is opt-in and the no-preset case is unchanged.
#[cfg(unix)]
#[tokio::test]
async fn no_floor_keeps_disable_ocap_bit_for_bit() {
    let _l = env_lock().await;
    let _on = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path());
    let out = run_tool_with_floor(
        "run_command",
        serde_json::json!({"command": "echo no-floor-ok"}),
        ws.path(),
        &caveats,
        None,
    )
    .await;
    assert_eq!(out, "no-floor-ok\n", "no floor ⇒ bypass unchanged");
}

/// #2315: grounds the host 127 rule's mocked tests in the real host shell
/// (bash, else sh). A program the shell names as not found and that does not
/// resolve is `unavailable`; a bare `exit 127` names nothing and failed.
#[cfg(unix)]
#[tokio::test]
async fn host_shell_127_wording_grounds_the_named_missing_rule() {
    use crate::ExecOutcome;
    // Other shell fixtures mutate process-wide engine and authority settings.
    let _l = env_lock().await;
    let ws = tempfile::TempDir::new().unwrap();
    for (cmd, expected) in [
        (
            "newt-absent-binary-xyzzy-2315 --version",
            ExecOutcome::Unavailable,
        ),
        ("exit 127", ExecOutcome::Failed),
    ] {
        let envelope = super::shell::host_shell_dispatch(
            super::shell::ShellRoute::BashSh,
            cmd,
            &ws.path().to_string_lossy(),
            None,
            None,
            Default::default(),
        )
        .await
        .expect("host shell runs");
        assert_eq!(envelope["exit_code"], 127, "{envelope}");
        let (_, class) =
            super::shell::host_result(&envelope, |_| String::new(), Default::default());
        assert_eq!(class, expected, "{cmd}: {envelope}");
    }
}

/// Envelope parity (#297): the host-shell envelope is structurally
/// identical to the bridle one — `exit_code` / `stdout` / `stderr` /
/// `sandbox_kind`, `denied`/`denials` omitted (⇒ not denied) — so the
/// existing envelope readers apply unchanged.
#[cfg(unix)]
#[tokio::test]
async fn host_shell_envelope_matches_the_bridle_shape() {
    let _l = env_lock().await;
    let ws = tempfile::TempDir::new().unwrap();
    let envelope = super::shell::host_shell_dispatch(
        super::shell::ShellRoute::BashSh,
        "echo out; echo err >&2; exit 3",
        &ws.path().to_string_lossy(),
        None,
        None,
        Default::default(),
    )
    .await
    .expect("host shell runs");
    assert_eq!(envelope["exit_code"], 3);
    assert_eq!(envelope["stdout"], "out\n");
    assert_eq!(envelope["stderr"], "err\n");
    assert_eq!(envelope["sandbox_kind"], "none");
    // Omitted exactly as the bridle envelope omits them on the
    // nothing-was-denied path — `envelope_denied` reads it natively.
    assert!(envelope.get("denied").is_none(), "got: {envelope}");
    assert!(envelope.get("denials").is_none(), "got: {envelope}");
    assert!(!envelope_denied(&envelope));
    // And the shared formatter renders it like any confined result — which
    // since #1969 means a nonzero exit is marked as a failure ahead of its
    // output, so the ledger's `ok` bit stops reading a failing command as a
    // success. The streams themselves are untouched.
    assert_eq!(
        shell_envelope_output(&envelope, 20, false, false, None, None),
        "error: command exited 3\nout\nerr\n"
    );
}

#[test]
fn decode_shell_stream_preserves_valid_utf8() {
    let text = "// ── Model — test ──\n";
    assert_eq!(decode_shell_stream(text.as_bytes()), text);
}

#[test]
fn decode_shell_stream_repairs_bsd_cat_v_utf8_notation() {
    // This is what macOS/BSD `cat -v` emits for "─ —\n" in a UTF-8
    // locale: the leading e2 byte is raw, while continuation bytes are
    // rendered as M-^T/M-^@ etc. A lossy decode would display
    // "�M-^TM-^@ �M-^@M-^T".
    let cat_v = b"\xe2M-^TM-^@ \xe2M-^@M-^T\n";
    assert_eq!(decode_shell_stream(cat_v), "─ —\n");
}

#[test]
fn decode_shell_stream_repairs_two_byte_bsd_cat_v_notation() {
    // "é" is c3 a9; BSD `cat -v` leaves c3 raw and renders a9 as M-).
    let cat_v = b"caf\xc3M-)\n";
    assert_eq!(decode_shell_stream(cat_v), "café\n");
}

/// The venv/PATH prefix logic rides the HOST-BYPASS path unchanged: the
/// `export VIRTUAL_ENV=…; export PATH=…;` prefix is prepended to the
/// `--yolo` command, which runs on a real `/bin/sh` where `export` works.
/// (The confined path no longer gets the prefix — it uses the env seam;
/// see `confined_dispatch_uses_env_seam_not_export_prefix_783`.)
#[cfg(unix)]
#[tokio::test]
async fn yolo_keeps_the_venv_prefix_logic() {
    let _l = env_lock().await;
    let _on = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let _venv = EnvVar::set("NEWT_VENV", "/opt/fake-venv");
    let _virtual = EnvVar::unset("VIRTUAL_ENV");
    let _paths = EnvVar::unset("NEWT_EXEC_PATHS");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path());
    let out = run_tool(
        "run_command",
        serde_json::json!({"command": "echo \"$VIRTUAL_ENV\""}),
        ws.path(),
        &caveats,
    )
    .await;
    assert_eq!(out, "/opt/fake-venv\n");
}

/// In --yolo mode an unrestricted fs mutation prompt must not read EOF as
/// a human decline. The flag is already an explicit interactive override,
/// so final write/delete confirms auto-accept instead of auto-skipping.
#[tokio::test]
async fn yolo_auto_confirms_unrestricted_write_and_delete_prompts() {
    let _l = env_lock().await;
    let _on = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = Caveats::top();

    let out = run_tool(
        "write_file",
        serde_json::json!({"path": "auto.txt", "content": "ok\n"}),
        ws.path(),
        &caveats,
    )
    .await;
    assert!(out.starts_with("wrote auto.txt"), "got: {out}");
    assert_eq!(
        std::fs::read_to_string(ws.path().join("auto.txt")).unwrap(),
        "ok\n"
    );

    let out = run_tool(
        "delete_file",
        serde_json::json!({"path": "auto.txt"}),
        ws.path(),
        &caveats,
    )
    .await;
    assert!(out.starts_with("deleted auto.txt"), "got: {out}");
    assert!(
        !ws.path().join("auto.txt").exists(),
        "yolo-confirmed delete must remove the file"
    );
}

/// **The `--yolo` confirm's rendered bytes, pinned** (C0a, #1856).
///
/// A0's sweep found this form had no byte coverage at all: only the
/// alias-absence property and the fail-closed outcomes were tested, so
/// the string the operator reads was free to drift. C0a moves this
/// rendering from `Question::terminal_text` to `markup::plain::render`,
/// and changing an untested rendering path inside a byte-identity slice
/// is exactly the shape that slice must not have — so the gap closes
/// here rather than being inherited by D0.
#[test]
fn mutation_confirm_renders_its_frozen_form() {
    // D0 (#1878): built directly, no legacy `Question` in the middle. The
    // FROZEN BYTES below are unchanged, which is the whole point — this
    // test is what proves the migration moved the construction without
    // moving what the operator reads.
    let definition = mutation_confirm_definition("delete `auto.txt`?");
    assert_eq!(
        crate::markup::plain::render(&definition),
        "delete `auto.txt`?\n[y] to confirm\n[n] to skip"
    );
    // The hidden `Y`/`N` aliases parse but are never advertised
    // (BHV-PROMPT-005).
    let rendered = crate::markup::plain::render(&definition);
    assert!(!rendered.contains('Y'), "alias rendered: {rendered}");
    assert!(!rendered.contains('N'), "alias rendered: {rendered}");
}

/// Direct coverage of the fs-mutation confirm guard's parsing + fail-closed
/// contract, without the full `execute_tool` path. Proves defect 3 (uppercase
/// `Y` confirms again) and defect 2 (every non-answer outcome denies).
#[tokio::test]
async fn unrestricted_mutation_confirm_accepts_y_case_insensitively_and_fails_closed() {
    let _l = env_lock().await;
    let _off = EnvVar::unset("NEWT_DISABLE_OCAP");
    // fs_write = Scope::All → the guard actually prompts (does not bail true).
    let caveats = Caveats::top();

    struct ScriptGate(HumanQuestionOutcome);
    impl super::PermissionGate for ScriptGate {
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask(&mut self, _r: &[super::PermissionRequest]) -> super::PermissionDecision {
            super::PermissionDecision::Deny
        }
        fn ask_question(&mut self, _q: &str) -> HumanQuestionOutcome {
            self.0.clone()
        }
    }

    fn confirm(caveats: &Caveats, outcome: Option<HumanQuestionOutcome>) -> bool {
        match outcome {
            Some(o) => {
                let mut gate = ScriptGate(o);
                let mut g: Option<&mut dyn super::PermissionGate> = Some(&mut gate);
                confirm_unrestricted_fs_mutation(caveats, &mut g, "overwrite ~/x?")
            }
            None => {
                let mut g: Option<&mut dyn super::PermissionGate> = None;
                confirm_unrestricted_fs_mutation(caveats, &mut g, "overwrite ~/x?")
            }
        }
    }

    // defect 3: lowercase and uppercase Y both confirm.
    assert!(confirm(
        &caveats,
        Some(HumanQuestionOutcome::Answer("y".into()))
    ));
    assert!(confirm(
        &caveats,
        Some(HumanQuestionOutcome::Answer("Y".into()))
    ));
    // any other answer denies (n, N, junk, empty).
    for a in ["n", "N", "maybe", ""] {
        assert!(
            !confirm(&caveats, Some(HumanQuestionOutcome::Answer(a.into()))),
            "answer {a:?} must not confirm the mutation"
        );
    }
    // defect 2: every non-answer outcome fails closed (mutation denied).
    for o in [
        HumanQuestionOutcome::Unavailable,
        HumanQuestionOutcome::Cancelled,
        HumanQuestionOutcome::ExitRequested,
        HumanQuestionOutcome::InputClosed,
        HumanQuestionOutcome::InputFailed,
    ] {
        assert!(
            !confirm(&caveats, Some(o.clone())),
            "outcome {o:?} must fail closed"
        );
    }
    // no gate at all → denied.
    assert!(!confirm(&caveats, None));
}

/// Non-yolo unrestricted fs mutations still ask, but through the
/// PermissionGate question seam. In the TUI that seam owns
/// PromptStdinGuard, so cbreak/VMIN=0 stdin cannot auto-answer "not y".
#[tokio::test]
async fn unrestricted_write_and_delete_confirm_through_permission_gate() {
    struct ConfirmGate {
        answer: Option<String>,
        questions: Vec<String>,
    }
    impl super::PermissionGate for ConfirmGate {
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask(&mut self, _requests: &[super::PermissionRequest]) -> super::PermissionDecision {
            super::PermissionDecision::Deny
        }
        fn ask_question(&mut self, question: &str) -> HumanQuestionOutcome {
            self.questions.push(question.to_string());
            self.answer.clone().map_or(
                HumanQuestionOutcome::Unavailable,
                HumanQuestionOutcome::Answer,
            )
        }
    }

    let _l = env_lock().await;
    let _off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = Caveats::top();
    let mut gate = ConfirmGate {
        answer: Some("y".to_string()),
        questions: Vec::new(),
    };

    let out = execute_tool(
        "write_file",
        &serde_json::json!({"path": "guarded.txt", "content": "ok\n"}),
        &ws.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None, // memory_source
        Some(&mut gate),
        None,
        None, // git_tool
        None, // crew_runner
        None, // scratchpad_store
        None, // code_search
        None, // where_is
        None, // experience_store
        None, // step_ledger
    )
    .await;
    assert!(out.starts_with("wrote guarded.txt"), "got: {out}");
    assert_eq!(
        std::fs::read_to_string(ws.path().join("guarded.txt")).unwrap(),
        "ok\n"
    );

    let out = execute_tool(
        "delete_file",
        &serde_json::json!({"path": "guarded.txt"}),
        &ws.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None, // memory_source
        Some(&mut gate),
        None,
        None, // git_tool
        None, // crew_runner
        None, // scratchpad_store
        None, // code_search
        None, // where_is
        None, // experience_store
        None, // step_ledger
    )
    .await;
    assert!(out.starts_with("deleted guarded.txt"), "got: {out}");
    assert!(!ws.path().join("guarded.txt").exists());
    assert_eq!(
        gate.questions,
        vec![
            "Write this file? [y/N]\n[y] to confirm\n[n] to skip".to_string(),
            "Delete this file? [y/N]\n[y] to confirm\n[n] to skip".to_string(),
        ]
    );
}

/// #783 regression (Bug A): the confined-shell dispatch carries the RAW
/// user command and the venv via agent-bridle's structured `env` seam — NOT
/// an `export …;` prefix on `cmd`. The old code built
/// `{ "cmd": cmd_with_venv, "cwd": … }` (the prefixed form), and the
/// confined safe-subset engine refuses an `export` builtin on a compound
/// command, which is the bug. Pure: builds the dispatch args only, no spawn.
#[tokio::test]
async fn confined_dispatch_uses_env_seam_not_export_prefix_783() {
    let _l = env_lock().await;
    let _venv = EnvVar::set("NEWT_VENV", "/opt/fake-venv");
    let _virtual = EnvVar::unset("VIRTUAL_ENV");
    let _paths = EnvVar::unset("NEWT_EXEC_PATHS");

    // The literal failing case from #783.
    let cmd = "hostname; sw_vers 2>/dev/null | head -1; uname -s";
    let args = confined_dispatch_args(cmd, "/work/dir", &Caveats::top());

    // The command is passed RAW — no `export …;` prefix smuggled in.
    assert_eq!(args["cmd"], cmd);
    assert!(
        !args["cmd"]
            .as_str()
            .expect("cmd is a string")
            .contains("export "),
        "confined cmd must not carry an export prefix: {args}"
    );
    assert_eq!(args["cwd"], "/work/dir");

    // The venv rides the env seam: VIRTUAL_ENV + venv bin prepended to PATH.
    assert_eq!(args["env"]["VIRTUAL_ENV"], "/opt/fake-venv");
    let path = args["env"]["PATH"].as_str().expect("PATH in the env seam");
    assert!(
        path.starts_with("/opt/fake-venv/bin"),
        "venv bin must be prepended to PATH: {path}"
    );
}

/// #783: with neither venv input set, the env seam is empty (no spurious
/// VIRTUAL_ENV / PATH keys) — the no-venv invocation is unaffected.
#[tokio::test]
async fn confined_dispatch_env_seam_without_venv_783() {
    let _l = env_lock().await;
    let _venv = EnvVar::unset("NEWT_VENV");
    let _virtual = EnvVar::unset("VIRTUAL_ENV");
    let _paths = EnvVar::unset("NEWT_EXEC_PATHS");
    let _pass = EnvVar::unset("NEWT_SHELL_ENV_PASSTHROUGH"); // ⇒ default HOME+USER
    let _home = EnvVar::set("HOME", "/home/testuser");

    let args = confined_dispatch_args("ls -la", "/work/dir", &Caveats::top());
    assert_eq!(args["cmd"], "ls -la");
    let env = &args["env"];
    // #783: without a venv, no VIRTUAL_ENV / PATH override is injected...
    assert!(
        env.get("VIRTUAL_ENV").is_none(),
        "no venv ⇒ no VIRTUAL_ENV: {args}"
    );
    #[cfg(not(target_os = "macos"))]
    assert!(
        env.get("PATH").is_none(),
        "no venv/exec-paths ⇒ no PATH override: {args}"
    );
    #[cfg(target_os = "macos")]
    if let Some(developer) = crate::confined_exec::selected_developer_directory() {
        assert!(env["PATH"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{developer}/usr/bin")));
    } else {
        assert!(env.get("PATH").is_none());
    }
    // ...but HOME now passes through so brush can expand `~` (the confined
    // shell had NO env before, so `~` stayed literal and left `~/…` debris),
    // and SHELL identifies the confined engine.
    assert_eq!(
        env["HOME"], "/home/testuser",
        "HOME must pass through: {args}"
    );
    assert!(
        env.get("SHELL").is_some(),
        "SHELL must identify the confined engine: {args}"
    );
}

/// #3151: the confined shell's PATH carries the pack after the venv and the explicit
/// roots and ahead of the host's tools, and only when the caller decided it is usable.
#[tokio::test]
async fn the_confined_path_carries_the_pack_only_when_given_it() {
    let _l = env_lock().await;
    let _venv = EnvVar::set("NEWT_VENV", "/opt/fake-venv");
    let _virtual = EnvVar::unset("VIRTUAL_ENV");
    let _paths = EnvVar::set("NEWT_EXEC_PATHS", "/opt/roots");
    let _host = EnvVar::set("PATH", "/usr/bin:/bin");
    let pack = std::path::Path::new("/opt/newt/tools");

    let with = confined_dispatch_args_with("ls", "/w", Some(pack));
    let path = with["env"]["PATH"].as_str().expect("PATH in the env seam");
    assert!(
        path.starts_with("/opt/fake-venv/bin:/opt/roots:/opt/newt/tools:"),
        "the pack follows the venv and the roots: {path}"
    );
    assert!(
        path.ends_with(":/usr/bin:/bin"),
        "the host's PATH follows: {path}"
    );

    let without = confined_dispatch_args_with("ls", "/w", None);
    let path = without["env"]["PATH"]
        .as_str()
        .expect("PATH in the env seam");
    assert!(path.starts_with("/opt/fake-venv/bin:/opt/roots:"), "{path}");
    assert!(
        !path.contains("/opt/newt/tools"),
        "no pack, no entry: {path}"
    );
}

/// #3151: an unpinned pack must stay off the confined PATH. On macOS a bare name grants
/// only the system directories, so the kernel refuses a pack tool whose exact path was
/// not pinned at startup, and a pack ahead of the host's `PATH` would shadow the host's
/// working tool with it (the pins refuse a group-writable keg or a pack under the
/// workspace).
#[test]
fn the_confined_pack_follows_the_session_grants() {
    let pack = Some(std::path::PathBuf::from("/opt/newt/tools"));
    let bare = Caveats {
        exec: Scope::only(["tail".into(), "grep".into()]),
        ..Caveats::top()
    };
    let pinned = Caveats {
        exec: Scope::only(["tail".into(), "/opt/newt/tools/tail".into()]),
        ..Caveats::top()
    };
    assert_eq!(
        confined_tools(pack.clone(), &bare),
        None,
        "bare names do not reach the pack"
    );
    assert_eq!(
        confined_tools(pack.clone(), &pinned),
        pack,
        "a pinned pack tool admits the pack"
    );
    assert_eq!(
        confined_tools(pack.clone(), &Caveats::top()),
        pack,
        "unrestricted exec needs no pin"
    );
    assert_eq!(
        confined_tools(None, &pinned),
        None,
        "no pack, nothing to admit"
    );
}

/// Grounds `the_confined_pack_follows_the_session_grants` with the real macOS kernel
/// sandbox (#3151). A bare `tail` grant reaches only the system directories, so a pack
/// ahead of the host's PATH whose `tail` was not pinned breaks every `tail`; the gate keeps
/// that pack off and the host's runs. A pinned pack is on the PATH and its `tail` runs. The
/// pack's `tail` is a script that prints `carried`, so the output says which one ran.
#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "real macOS kernel sandbox; run serially in integration tier"]
#[cfg(feature = "confine")]
async fn a_confined_tail_survives_an_unpinned_pack_and_runs_a_pinned_one() {
    use std::os::unix::fs::PermissionsExt;
    let _lock = env_lock().await;
    let _pt = EnvVar::unset("NEWT_SHELL_ENV_PASSTHROUGH");
    let _config = EnvVar::set("NEWT_CONFIG_DIR", "/nonexistent-newt-pack-test");
    let _engine = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    let _venv = EnvVar::unset("NEWT_VENV");
    let _virtual = EnvVar::unset("VIRTUAL_ENV");
    let _paths = EnvVar::unset("NEWT_EXEC_PATHS");

    let workspace = tempfile::tempdir().expect("workspace");
    let cwd = std::fs::canonicalize(workspace.path()).unwrap();
    let cwd = cwd.to_str().unwrap().to_string();
    std::fs::write(std::path::Path::new(&cwd).join("data.txt"), "a\nb\n").unwrap();
    let make_pack = |root: &std::path::Path| {
        let tools = root.join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        // A script, not a copy of a system binary: those are arm64e and the kernel kills
        // a copy that runs from another path.
        std::fs::write(tools.join("tail"), "#!/bin/sh\necho carried\n").unwrap();
        std::fs::set_permissions(tools.join("tail"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        for dir in [root, tools.as_path()] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::canonicalize(tools).unwrap()
    };
    let session = |read: Vec<String>, write: Scope<String>| Caveats {
        exec: Scope::only(["tail".into(), "sh".into()]),
        fs_read: Scope::only(read),
        fs_write: write,
        ..Caveats::top()
    };
    let run = |args: serde_json::Value, caveats: Caveats| async move {
        super::shell::dispatch_bridled_shell(args, &caveats, None)
            .await
            .expect("confined dispatch")
    };
    let command = "tail data.txt";

    // A pack inside the session's write root: trust refuses the pin.
    let untrusted = make_pack(&std::path::Path::new(&cwd).join("newt"));
    let mut inside = session(vec![cwd.clone()], Scope::only([cwd.clone()]));
    crate::exec_grants::resolve_basenames(&mut inside, Some(untrusted.as_os_str()));
    assert!(
        !crate::exec_grants::pack_is_granted(&untrusted, &inside.exec),
        "refused, so not granted"
    );
    let broken = run(
        confined_dispatch_args_with(command, &cwd, Some(&untrusted)),
        inside.clone(),
    )
    .await;
    eprintln!("unpinned pack on the PATH: {broken}");
    assert_ne!(
        broken["stdout"].as_str(),
        Some("a\nb\n"),
        "the unpinned pack shadows the host's tail: {broken}"
    );
    let gated = confined_tools(Some(untrusted), &inside);
    let host = run(
        confined_dispatch_args_with(command, &cwd, gated.as_deref()),
        inside,
    )
    .await;
    eprintln!("unpinned pack kept off the PATH: {host}");
    assert_eq!(host["exit_code"], 0, "{host}");
    assert_eq!(
        host["stdout"].as_str(),
        Some("a\nb\n"),
        "the host's tail ran: {host}"
    );

    // A pack outside every write root: the pin is granted and the pack's tail runs.
    let outside = tempfile::tempdir().expect("pack root");
    let trusted = make_pack(&std::fs::canonicalize(outside.path()).unwrap());
    let mut pinned = session(
        vec![cwd.clone(), trusted.to_str().unwrap().to_string()],
        Scope::none(),
    );
    crate::exec_grants::resolve_basenames(&mut pinned, Some(trusted.as_os_str()));
    let on_path = confined_tools(Some(trusted), &pinned);
    assert!(on_path.is_some(), "pinned, so on the PATH");
    let carried = run(
        confined_dispatch_args_with(command, &cwd, on_path.as_deref()),
        pinned,
    )
    .await;
    eprintln!("pinned pack on the PATH: {carried}");
    assert_eq!(carried["exit_code"], 0, "{carried}");
    assert_eq!(
        carried["stdout"].as_str(),
        Some("carried\n"),
        "the pack's tail ran: {carried}"
    );
}

/// fs fence under yolo (#297): the newt-native workspace fence is NOT
/// bypassed — a write/read outside the granted scope keeps the standard
/// denial bit-for-bit. Yolo is unconfined exec, never authority-off.
#[tokio::test]
async fn yolo_keeps_the_fs_workspace_fence() {
    let _l = env_lock().await;
    let _on = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path());
    let escape = "/definitely-outside-the-fence/escape.txt";
    // The denial names the WORKSPACE-JOINED path (#2629), not the model's raw
    // spelling. On Windows, joining this rooted-but-driveless literal onto an
    // absolute workspace keeps the workspace's own drive prefix (e.g.
    // `C:/definitely-outside-the-fence/escape.txt`) rather than replacing the
    // path outright, so the expected value must be computed with the SAME
    // join the production code performs — a hardcoded Unix-style literal
    // only matched by coincidence on platforms where join fully replaces an
    // absolute path (round 3 review item 2).
    #[allow(clippy::join_absolute_paths)] // intentional: mirrors production's own join exactly
    let escape_full = ws.path().join(escape).to_string_lossy().into_owned();
    let out = run_tool(
        "write_file",
        serde_json::json!({"path": escape, "content": "nope"}),
        ws.path(),
        &caveats,
    )
    .await;
    assert_eq!(out, denied_fs_result("fs_write", &escape_full));
    assert!(!std::path::Path::new(&escape_full).exists());

    let out = run_tool(
        "delete_file",
        serde_json::json!({"path": escape}),
        ws.path(),
        &caveats,
    )
    .await;
    assert_eq!(out, denied_fs_result("fs_write", &escape_full));

    let outside_read = "/etc/hostname";
    #[allow(clippy::join_absolute_paths)] // intentional: mirrors production's own join exactly
    let outside_read_full = ws.path().join(outside_read).to_string_lossy().into_owned();
    let out = run_tool(
        "read_file",
        serde_json::json!({"path": outside_read}),
        ws.path(),
        &caveats,
    )
    .await;
    assert_eq!(out, denied_fs_result("fs_read", &outside_read_full));
}

/// Precedence (#297): with both `--disable-ocap` and a #263 gate present,
/// exec never prompts — nothing is denied, so the gate is structurally
/// unreachable for run_command. (fs prompting stays live; the fs-fence
/// test above and the #263 suite cover that axis.)
#[cfg(unix)]
#[tokio::test]
async fn yolo_never_consults_the_permission_gate_for_exec() {
    struct PanicGate;
    impl super::PermissionGate for PanicGate {
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask(&mut self, requests: &[super::PermissionRequest]) -> super::PermissionDecision {
            panic!("yolo exec must never prompt, but the gate was asked: {requests:?}");
        }
        fn ask_question(&mut self, question: &str) -> HumanQuestionOutcome {
            panic!("yolo exec must never prompt, but the gate was asked: {question:?}");
        }
    }
    let _l = env_lock().await;
    let _on = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path());
    let mut gate = PanicGate;
    let out = execute_tool(
        "run_command",
        &serde_json::json!({"command": "echo no-prompt"}),
        &ws.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None, // memory_source
        Some(&mut gate),
        None,
        None, // git_tool
        None, // crew_runner
        None, // scratchpad_store
        None, // code_search
        None, // where_is
        None, // experience_store
        None, // step_ledger
    )
    .await;
    assert_eq!(out, "no-prompt\n");
}

/// The corrective tool-name guard still answers BEFORE the bypass: yolo
/// changes where commands run, not what counts as a command.
#[tokio::test]
async fn yolo_keeps_the_tool_name_corrective_guard() {
    let _l = env_lock().await;
    let _on = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path());
    let out = run_tool(
        "run_command",
        serde_json::json!({"command": "read_file foo.txt"}),
        ws.path(),
        &caveats,
    )
    .await;
    assert!(out.contains("is a tool, not a shell command"), "got: {out}");
}

// --- facade P4 (#780): hidden tool-call routing dispatch ---------------

/// Even when a legacy Git collaborator is installed, native shell commands
/// must not dispatch through its narrower operation interface.
#[cfg(any(windows, feature = "confine"))]
struct UnexpectedEmbeddedGit;
#[cfg(any(windows, feature = "confine"))]
impl crate::agentic::GitTool for UnexpectedEmbeddedGit {
    fn dispatch(
        &self,
        op: &str,
        _args: &serde_json::Value,
        _caps: &crate::git_caveats::GitCaveats,
        _session: &Caveats,
    ) -> Result<String, String> {
        panic!("native command reached the embedded Git operation {op}");
    }
}

#[cfg(any(windows, feature = "confine"))]
async fn run_command_with_legacy_git(
    command: &str,
    ws: &std::path::Path,
    caveats: &Caveats,
) -> String {
    execute_tool(
        "run_command",
        &serde_json::json!({ "command": command }),
        &ws.to_string_lossy(),
        false,
        20,
        caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None, // memory_source
        None, // permission_gate
        None, // exec_floor
        Some(&UnexpectedEmbeddedGit as &dyn crate::agentic::GitTool),
        None, // crew_runner
        None, // scratchpad_store
        None, // code_search
        None, // where_is
        None, // experience_store
        None, // step_ledger
    )
    .await
}

#[cfg(target_os = "windows")]
#[cfg(feature = "confine")]
async fn run_command_with_legacy_git_and_gate(
    command: &str,
    ws: &std::path::Path,
    caveats: &Caveats,
    permission_gate: &mut dyn super::PermissionGate,
) -> String {
    execute_tool(
        "run_command",
        &serde_json::json!({ "command": command }),
        &ws.to_string_lossy(),
        false,
        20,
        caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None, // memory_source
        Some(permission_gate),
        None, // exec_floor
        Some(&UnexpectedEmbeddedGit as &dyn crate::agentic::GitTool),
        None, // crew_runner
        None, // scratchpad_store
        None, // code_search
        None, // where_is
        None, // experience_store
        None, // step_ledger
    )
    .await
}

/// The routing switch reads fail-closed (only the exact `1`), and it is a
/// DISTINCT mechanism from `ocap_disabled` (§7-F5): asserting `NEWT_NO_ROUTE`
/// never moves `ocap_disabled`, and asserting `NEWT_DISABLE_OCAP` never moves
/// `routing_disabled`. The two switches can never alias.
#[test]
fn routing_disabled_requires_exactly_1_and_is_independent_of_ocap() {
    let _l = crate::process_env::lock();
    let _no_ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
    {
        let _unset = EnvVar::unset("NEWT_NO_ROUTE");
        assert!(!routing_disabled(), "absent ⇒ routing stays on");
    }
    for (value, expected) in [("1", true), ("0", false), ("", false), ("true", false)] {
        let _set = EnvVar::set("NEWT_NO_ROUTE", value);
        assert_eq!(routing_disabled(), expected, "NEWT_NO_ROUTE={value:?}");
        // F5: turning routing off NEVER turns on the L3-off unconfine.
        assert!(
            !ocap_disabled(),
            "NEWT_NO_ROUTE must not imply --disable-ocap"
        );
    }
    // And the inverse: --disable-ocap must not imply --no-route.
    let _unset_route = EnvVar::unset("NEWT_NO_ROUTE");
    let _on_ocap = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    assert!(ocap_disabled());
    assert!(
        !routing_disabled(),
        "--disable-ocap must not imply --no-route"
    );
}

/// F11 (verify-routing-f11b): the fix for the model that never calls
/// `lifecycle` and instead runs `run_command "cargo test …"`, which times
/// out under the 60s exec wall (2485-r5/r6 measured 6 headless replays never
/// reaching `lifecycle`, even after the fix landed). A recognised build
/// invocation now routes to the confined build lane's own
/// gate/`leq`-authority path — proven here by a gate that DENIES and records
/// the request, so the test stays in the fully-mocked unit tier (no real
/// `cargo` subprocess): the denial message alone proves the call reached the
/// build lane (not the 60s `run_command` exec path) and that it carries the
/// model's LITERAL argv, never a resolved phase command.
#[cfg(feature = "confine")]
#[tokio::test]
async fn routed_cargo_test_reaches_the_confined_build_lane() {
    struct RecordingDenyGate {
        seen: Option<super::PermissionRequest>,
    }
    impl super::PermissionGate for RecordingDenyGate {
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask(&mut self, requests: &[super::PermissionRequest]) -> super::PermissionDecision {
            self.seen = requests.first().cloned();
            super::PermissionDecision::Deny
        }
        fn ask_question(&mut self, _question: &str) -> HumanQuestionOutcome {
            HumanQuestionOutcome::Cancelled
        }
    }

    let _l = env_lock().await;
    let _route_on = EnvVar::unset("NEWT_NO_ROUTE");
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path());
    let mut gate = RecordingDenyGate { seen: None };
    let out = execute_tool(
        "run_command",
        &serde_json::json!({ "command": "cargo test -p newt-core" }),
        &ws.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None, // memory_source
        Some(&mut gate),
        None,
        None, // git_tool
        None, // crew_runner
        None, // scratchpad_store
        None, // code_search
        None, // where_is
        None, // experience_store
        None, // step_ledger
    )
    .await;

    assert!(
        out.contains("routed `cargo test -p newt-core` to the confined build lane")
            && out.contains("30 min limit")
            && out.contains("network denied"),
        "rendered result must say it ran in the build lane with its limit; got: {out}"
    );
    assert!(
        out.contains("capability denied") && out.contains("build authority"),
        "denied gate must refuse via the same build-authority path lifecycle action=build \
         uses, not silently run; got: {out}"
    );
    let reason = gate
        .seen
        .expect("the build-lane gate/leq path must be consulted")
        .reason;
    assert!(
        reason.contains("cargo test -p newt-core"),
        "the permission reason must show the model's LITERAL argv, not a resolved \
         phase command; got: {reason}"
    );
}

/// TDD: a routed read goes through the SAME fs floor — routing is NOT a
/// bypass. An out-of-scope `cat /etc/shadow` routes to `read_file` and is
/// denied by `fs_read` exactly as a direct `read_file` would be (the denial
/// short-circuits before any real fs access). The `fs_read` denial wording
/// also proves it reached the `read_file` arm (vs. the exec/shell path).
#[tokio::test]
async fn routed_cat_goes_through_the_fs_floor_not_a_bypass() {
    let _l = env_lock().await;
    let _route_on = EnvVar::unset("NEWT_NO_ROUTE");
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    // #1243 Leg 1: pin safe-subset (deterministic confined engine) so a
    // concurrent NEWT_FULL_ACCESS leak can't flip this to brush on Windows.
    let _eng = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path()); // fs_read scoped to ws only
    let out = run_tool(
        "run_command",
        serde_json::json!({ "command": "cat /etc/shadow" }),
        ws.path(),
        &caveats,
    )
    .await;
    assert!(
        out.contains("capability denied: fs_read does not permit") && out.contains("/etc/shadow"),
        "routed cat must hit the fs floor, not run unconfined; got: {out}"
    );
}

/// Grounds the routing table's native-Git decision with a real repository:
/// status observes an untracked file through the exec gate with scoped reads,
/// no write grant, and explicitly granted network/exec authority.
#[tokio::test]
#[cfg(feature = "confine")]
async fn native_git_status_requires_exec_and_reads_the_actual_repository() {
    let _l = env_lock().await;
    let _route_on = EnvVar::unset("NEWT_NO_ROUTE");
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let _eng = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    let ws = tempfile::TempDir::new().unwrap();
    let init = crate::git_hardening::hardened_git(ws.path(), &["init", "-q"])
        .unwrap()
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    // Measure a user-owned repository; preserve the confined exec/fs gates.
    #[cfg(windows)]
    crate::git_hardening::own_git_test_fixture(ws.path());
    std::fs::write(ws.path().join("native-only.txt"), "native evidence\n").unwrap();
    let mut caveats = caveats_no_exec(ws.path());
    caveats.fs_write = Scope::none();
    caveats.net = Scope::All;
    let denied = run_command_with_legacy_git("git status", ws.path(), &caveats).await;
    assert!(denied.contains("capability denied"), "{denied}");
    caveats.exec = Scope::All;
    let out = run_command_with_legacy_git("git status", ws.path(), &caveats).await;
    assert!(
        super::tool_result_ok(&out),
        "confined git status must succeed: {out}"
    );
    assert!(
        out.contains("native-only.txt"),
        "native Git must read the actual repository: {out}"
    );
    assert!(!out.contains("routed:"), "{out}");
    assert!(!ws.path().join(".git/index").exists());
    assert!(!ws.path().join(".git/index.lock").exists());
    let host = crate::git_hardening::hardened_git(ws.path(), &["status", "--short"])
        .unwrap()
        .output()
        .unwrap();
    assert!(
        host.status.success(),
        "later unconfined Git must still work: {host:?}"
    );
    assert!(String::from_utf8_lossy(&host.stdout).contains("native-only.txt"));
}

/// The documented operator-controlled host route is intentionally distinct
/// from the restricted AppContainer path: it preserves ordinary native Git
/// behavior rather than silently widening a confined invocation.
#[cfg(target_os = "windows")]
#[tokio::test]
async fn windows_disable_ocap_keeps_native_git_available() {
    let _l = env_lock().await;
    let _route_on = EnvVar::unset("NEWT_NO_ROUTE");
    let _ocap_on = EnvVar::set("NEWT_DISABLE_OCAP", "1");
    let _eng = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    let ws = tempfile::TempDir::new().unwrap();
    let init = crate::git_hardening::hardened_git(ws.path(), &["init", "-q"])
        .unwrap()
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    std::fs::write(ws.path().join("native-only.txt"), "host route evidence\n").unwrap();
    let out =
        run_command_with_legacy_git("git status", ws.path(), &caveats_no_exec(ws.path())).await;
    assert!(out.contains("native-only.txt"), "{out}");
    assert!(super::tool_result_ok(&out), "{out}");
    assert!(!out.contains("routed:"), "{out}");
}

/// Grounds `sandbox_git_env_tests::ambient_config_is_ignored`: global and system
/// config point at the null device, even with a read grant for the global file.
/// Separately measures the AppContainer file-read boundary: explicit `--file`
/// access is denied without its read grant and allowed with one. No pure per-PR
/// guard in newt-core covers that AppContainer boundary. No ownership bypass.
#[cfg(windows)]
#[tokio::test]
#[ignore = "weekly/release real-resource tier; requires Windows AppContainer"]
#[cfg(feature = "confine")]
async fn run_command_windows_global_git_config_stays_ignored() {
    let _lock = env_lock().await;
    let _route = EnvVar::unset("NEWT_NO_ROUTE");
    let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
    let _full = EnvVar::unset("NEWT_FULL_ACCESS");
    let _engine = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    let workspace = tempfile::tempdir().unwrap();
    let init = crate::git_hardening::hardened_git(workspace.path(), &["init", "-q"])
        .unwrap()
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    crate::git_hardening::own_git_test_fixture(workspace.path());
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join(".gitconfig");
    let config_path = config.to_str().unwrap();
    let root = workspace.path().to_str().unwrap();
    let write = crate::git_hardening::hardened_git(
        workspace.path(),
        &["config", "--file", config_path, "safe.directory", root],
    )
    .unwrap()
    .output()
    .unwrap();
    assert!(write.status.success(), "{write:?}");
    let host = crate::git_hardening::hardened_git(
        workspace.path(),
        &["config", "--file", config_path, "--get", "safe.directory"],
    )
    .unwrap()
    .output()
    .unwrap();
    assert!(host.status.success(), "{host:?}");
    assert_eq!(String::from_utf8(host.stdout).unwrap().trim(), root);
    let _home = EnvVar::set("HOME", home.path().to_str().unwrap());
    let _passthrough = EnvVar::set("NEWT_SHELL_ENV_PASSTHROUGH", "HOME");
    let mut caveats = caveats_no_exec(workspace.path());
    caveats.exec = Scope::All;
    caveats.net = Scope::All;
    caveats.fs_write = Scope::none();
    let command = "git config --global --get safe.directory";
    let denied = run_command_with_legacy_git(command, workspace.path(), &caveats).await;
    assert!(!super::tool_result_ok(&denied), "{denied}");
    assert!(
        denied.contains("command exited 1") && !denied.contains(root),
        "{denied}"
    );
    let explicit = format!("git config --file \"{config_path}\" --get safe.directory");
    let denied_file = run_command_with_legacy_git(&explicit, workspace.path(), &caveats).await;
    assert!(!super::tool_result_ok(&denied_file), "{denied_file}");
    assert!(denied_file.contains("Permission denied"), "{denied_file}");
    caveats.fs_read = Scope::only([root.to_owned(), config_path.to_owned()]);
    let granted = run_command_with_legacy_git(&explicit, workspace.path(), &caveats).await;
    assert!(super::tool_result_ok(&granted), "{granted}");
    assert!(granted.contains(root), "{granted}");
    let global = run_command_with_legacy_git(command, workspace.path(), &caveats).await;
    assert!(
        global.contains("command exited 1") && !global.contains(root),
        "{global}"
    );
    eprintln!(
        "global safe.directory: ignored even with file grant; explicit file read needs grant"
    );
}

/// #1022: `run_command("rm file")` routes to the governed delete_file arm,
/// so deletion works under fs_write without requiring raw shell `rm`.
#[tokio::test]
async fn routed_rm_dispatches_through_delete_file() {
    let _l = env_lock().await;
    let _route_on = EnvVar::unset("NEWT_NO_ROUTE");
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let ws = tempfile::TempDir::new().unwrap();
    std::fs::write(ws.path().join("stale.txt"), "remove me\n").unwrap();
    let caveats = caveats_no_exec(ws.path());
    let out = run_tool(
        "run_command",
        serde_json::json!({ "command": "rm stale.txt" }),
        ws.path(),
        &caveats,
    )
    .await;
    assert!(out.starts_with("deleted stale.txt"), "got: {out}");
    assert!(
        !ws.path().join("stale.txt").exists(),
        "routed rm must remove the file through delete_file"
    );
}

/// The same exec boundary governs mutations: denial creates no index. On
/// Windows, this grounds the exec gate with a real AppContainer child and
/// verifies that its temporary index lock does not break later host Git.
#[tokio::test]
#[cfg(feature = "confine")]
async fn state_modifying_git_add_is_not_routed() {
    let _l = env_lock().await;
    let _route_on = EnvVar::unset("NEWT_NO_ROUTE");
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let _eng = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    let ws = tempfile::TempDir::new().unwrap();
    let init = crate::git_hardening::hardened_git(ws.path(), &["init", "-q"])
        .unwrap()
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    // Measure a user-owned repository; preserve the confined exec/fs gates.
    #[cfg(windows)]
    crate::git_hardening::own_git_test_fixture(ws.path());
    std::fs::write(ws.path().join("stage-me.txt"), "stage this file\n").unwrap();
    let mut caveats = caveats_no_exec(ws.path());
    caveats.net = Scope::All;
    let denied = run_command_with_legacy_git("git add stage-me.txt", ws.path(), &caveats).await;
    assert!(denied.contains("capability denied"), "{denied}");
    assert!(!ws.path().join(".git/index").exists());
    caveats.exec = Scope::All;
    let out = run_command_with_legacy_git("git add stage-me.txt", ws.path(), &caveats).await;
    assert!(
        !out.contains("routed"),
        "git add must NOT route to the git built-in; got: {out}"
    );
    let staged =
        crate::git_hardening::hardened_git(ws.path(), &["diff", "--cached", "--name-only"])
            .unwrap()
            .output()
            .unwrap();
    assert!(staged.status.success(), "{staged:?}; dispatch: {out}");
    assert!(
        super::tool_result_ok(&out),
        "confined git add must succeed: {out}"
    );
    assert!(
        !ws.path().join(".git/index.lock").exists(),
        "git add left a stale lock: {out}"
    );
    assert_eq!(
        String::from_utf8(staged.stdout).unwrap().trim(),
        "stage-me.txt",
        "native dispatch must actually stage the file: {out}"
    );
}

/// An interactive exec grant retries once with the freshly minted caveats. On
/// Windows that retry must run native Git under AppContainer and stage the file.
#[cfg(target_os = "windows")]
#[tokio::test]
#[cfg(feature = "confine")]
async fn native_git_exec_grant_retry_stages_under_appcontainer() {
    let _l = env_lock().await;
    let _route_on = EnvVar::unset("NEWT_NO_ROUTE");
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let _eng = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    let ws = tempfile::TempDir::new().unwrap();
    let init = crate::git_hardening::hardened_git(ws.path(), &["init", "-q"])
        .unwrap()
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    // Measure a user-owned repository; preserve the confined exec/fs gates.
    #[cfg(windows)]
    crate::git_hardening::own_git_test_fixture(ws.path());
    std::fs::write(ws.path().join("retry-me.txt"), "retry evidence\n").unwrap();

    struct GrantExecGate {
        requests: Vec<super::PermissionRequest>,
        granted: Caveats,
    }
    impl super::PermissionGate for GrantExecGate {
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask(&mut self, requests: &[super::PermissionRequest]) -> super::PermissionDecision {
            self.requests.extend_from_slice(requests);
            super::PermissionDecision::Allow(self.granted.clone())
        }
        fn ask_question(&mut self, _: &str) -> super::HumanQuestionOutcome {
            super::HumanQuestionOutcome::Unavailable
        }
    }

    let mut caveats = caveats_no_exec(ws.path());
    caveats.net = Scope::All;
    let mut granted = caveats.clone();
    granted.exec = Scope::All;
    let mut gate = GrantExecGate {
        requests: vec![],
        granted,
    };
    let out = run_command_with_legacy_git_and_gate(
        "git add retry-me.txt",
        ws.path(),
        &caveats,
        &mut gate,
    )
    .await;
    assert!(
        super::tool_result_ok(&out),
        "the post-grant retry must succeed: {out}"
    );
    assert_eq!(gate.requests.len(), 1, "{out}");
    assert_eq!(gate.requests[0].kind, super::DenialKind::Exec, "{out}");
    assert_eq!(gate.requests[0].target, "git", "{out}");
    assert!(!ws.path().join(".git/index.lock").exists(), "{out}");
    let staged =
        crate::git_hardening::hardened_git(ws.path(), &["diff", "--cached", "--name-only"])
            .unwrap()
            .output()
            .unwrap();
    assert!(
        staged.status.success(),
        "later host Git must still work: {staged:?}"
    );
    assert_eq!(
        String::from_utf8(staged.stdout).unwrap().trim(),
        "retry-me.txt",
        "{out}"
    );
}

/// F5 (§7-F5): `--no-route` bypasses routing but NEVER disables L3. With
/// `NEWT_NO_ROUTE=1`, the same out-of-bounds `cat` is no longer routed to
/// `read_file` (no `fs_read` denial), yet it does NOT run unconfined — it
/// falls to the confined shell (env-seam real shell ⇒ denied), and
/// `ocap_disabled()` stays false. The boundary holds.
#[tokio::test]
async fn no_route_bypasses_routing_but_keeps_l3() {
    let _l = env_lock().await;
    let _route_off = EnvVar::set("NEWT_NO_ROUTE", "1");
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    // #1243 Leg 1: pin safe-subset (deterministic confined engine) so a
    // concurrent NEWT_FULL_ACCESS leak can't flip this to brush on Windows.
    let _eng = EnvVar::set("NEWT_SHELL_ENGINE", "safe-subset");
    assert!(routing_disabled() && !ocap_disabled(), "L2 off, L3 on");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = caveats_no_exec(ws.path());
    let out = run_tool(
        "run_command",
        serde_json::json!({ "command": "cat /etc/shadow" }),
        ws.path(),
        &caveats,
    )
    .await;
    // Routing was OFF ⇒ NOT rewritten to read_file (no fs_read denial)…
    assert!(
        !out.contains("fs_read does not permit"),
        "--no-route must not route to read_file; got: {out}"
    );
    // …and the command did NOT run unconfined: it took the confined shell
    // (env-seam real shell ⇒ denied — the L3 boundary held).
    assert!(
        out.contains(if crate::confined_exec::BACKEND_COMPILED {
            "capability denied"
        } else {
            "this build has no confined shell"
        }),
        "the L3 confined dispatch must still gate the command; got: {out}"
    );
}

/// The confined brush child does not inherit newt's env (`do_not_inherit_env`;
/// the `env` seam is the only import), so the temp dir its tools use must be
/// handed over EXPLICITLY, matching the write fence's scratch root — else a
/// configured scratch/`TMPDIR` is granted while the child defaults to `/tmp`,
/// which the fence denies. `NEWT_CHILD_TMPDIR` is published by the headless
/// confined lane from the same value the fence was built from.
#[tokio::test]
async fn confined_shell_env_carries_the_fence_scratch_root_as_tmpdir() {
    let _lock = env_lock().await;
    let _pt = EnvVar::unset("NEWT_SHELL_ENV_PASSTHROUGH");
    let _config = EnvVar::set("NEWT_CONFIG_DIR", "/nonexistent-newt-tmpdir-test");
    // newt's own TMPDIR is never passed through by accident.
    let _parent = EnvVar::set("TMPDIR", "/parent-only-tmpdir");
    {
        let _child = EnvVar::unset("NEWT_CHILD_TMPDIR");
        assert!(
            !venv_env_map().contains_key("TMPDIR"),
            "no root published, none passed"
        );
    }
    let _child = EnvVar::set("NEWT_CHILD_TMPDIR", "/srv/scratch");
    assert_eq!(
        venv_env_map().get("TMPDIR").map(String::as_str),
        Some("/srv/scratch")
    );
}

/// #3778: a tool call can name `build_exec` itself, so the arm, not the
/// router, has to hold that only a build tool gets the build lane. Before the
/// fix any argv reached `build_authorized`, and a covering session or an
/// earlier Build approval ran it unprompted. The name must match exactly: a
/// path such as `./cargo` is a workspace file, not the build tool.
#[tokio::test]
async fn issue_3778_build_exec_runs_only_a_build_tool() {
    let _l = env_lock().await;
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let ws = tempfile::TempDir::new().unwrap();
    let marker = ws.path().join("ran");
    let touch = format!("touch {}", marker.display());

    for argv in [
        vec!["sh", "-c", &touch],
        vec!["./cargo"],
        vec!["/tmp/x/make"],
    ] {
        let out = execute_tool(
            "build_exec",
            &serde_json::json!({ "argv": argv }),
            &ws.path().to_string_lossy(),
            false,
            20,
            &Caveats::top(),
            &mut NoMcp,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await;
        assert!(
            out.contains("build_exec runs only cargo, just or make"),
            "{argv:?} reached the build lane: {out}"
        );
    }
    assert!(!marker.exists());
}

/// #2533 round 2 (verify-routing-f11b item 1): the #2516 round-1 bug class
/// (a prepended routed note shifts an `error:`/failure prefix off the front
/// of the string, so the tool-result classifier reads a failure as success)
/// reappeared for the build route. RED before the fix: `run_confined_build_lane`
/// renders a failing command as `error: command exited N\n<output>`; the build
/// route PREPENDED `[routed …]` in front of that, so `tool_result_ok` saw the
/// note text first and returned `true` for a build that failed. Calling
/// `build_exec` directly (bypassing the `cargo`/`just` routing table, which
/// this test does not need) with a command that fails proves the ledgered
/// `ok` bit follows the exit code even through the routed note.
#[tokio::test]
async fn failed_routed_build_ledgers_not_ok() {
    let _l = env_lock().await;
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = Caveats::top();

    let out = execute_tool(
        "build_exec",
        &serde_json::json!({ "argv": ["cargo", "no-such-subcommand"] }),
        &ws.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None, // memory_source
        None, // permission_gate
        None,
        None, // git_tool
        None, // crew_runner
        None, // scratchpad_store
        None, // code_search
        None, // where_is
        None, // experience_store
        None, // step_ledger
    )
    .await;

    if crate::confined_exec::kernel_fs_fence_available() {
        assert!(
            !super::tool_result_ok(&out),
            "a routed build whose command failed must not read ok:true; got: {out}"
        );
        assert!(
            out.contains("routed `cargo no-such-subcommand` to the confined build lane"),
            "the routed note must still be present, appended after the failure \
             text, not prepended in front of it; got: {out}"
        );
    }

    // The passing case must still read ok:true — the fix must not flip both.
    let out_ok = execute_tool(
        "build_exec",
        &serde_json::json!({ "argv": ["cargo", "--version"] }),
        &ws.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;
    if crate::confined_exec::kernel_fs_fence_available() {
        assert!(
            super::tool_result_ok(&out_ok),
            "a routed build that PASSED must still read ok:true; got: {out_ok}"
        );
    }
}

/// #2533 round 2 (item 2): a quoted, `~`-relative, or globbed operand cannot
/// be routed faithfully — there is no shell downstream of the build lane to
/// expand it — so the classifier must gate the whole call to exec rather than
/// run a silently mangled argv. `cargo test -p newt-core` (no such token)
/// must still route.
#[test]
fn build_route_refuses_unsafe_argv_shapes() {
    use super::super::routing::{RouteDecision, RouteTable};
    let table = RouteTable::builtin();
    let cwd = std::path::Path::new("/never-matches-a-test-cwd");

    for cmd in [
        r#"cargo test "a b""#,
        "cargo test --manifest-path ~/x",
        "cargo build --bin *",
        r#"cargo test 'a b'"#,
        r"cargo test a\ b",
    ] {
        assert_eq!(
            table.classify(cmd, cwd, &newt_policy::caveats::Scope::All),
            RouteDecision::Exec,
            "{cmd:?} carries a token the shell would transform; it must gate to exec"
        );
    }

    assert!(
        matches!(
            table.classify(
                "cargo test -p newt-core",
                cwd,
                &newt_policy::caveats::Scope::All
            ),
            RouteDecision::Route {
                tool: "build_exec",
                ..
            }
        ),
        "a bare, unquoted argv must still route"
    );
}

/// #2533 round 2 (item 3): `just` itself searches the cwd AND every parent
/// directory for a justfile, so a workspace whose justfile sits one level up
/// must still route-and-run through the build lane's exec fallback — not
/// error — exactly as the shell path would have found it.
#[tokio::test]
async fn just_with_justfile_one_level_up_falls_back_to_exec_not_error() {
    let _l = env_lock().await;
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let root = tempfile::TempDir::new().unwrap();
    std::fs::write(
        root.path().join("justfile"),
        "check:\n\techo up-one-level\n",
    )
    .unwrap();
    let sub = root.path().join("crates/foo");
    std::fs::create_dir_all(&sub).unwrap();
    let caveats = Caveats::top();

    let out = execute_tool(
        "build_exec",
        &serde_json::json!({ "argv": ["just", "check"] }),
        &sub.to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;

    assert!(
        !out.starts_with("error: no justfile"),
        "a justfile one level up must be found, not reported missing; got: {out}"
    );
}

/// PR-F28 review, Blocker 2 (red first, real dispatch, offload on): a routed
/// `timeout 2 …` wrapper must leave the build lane at THAT 2-second wall, not
/// the lane's own 30-minute one — round 1 threw the model's own bound away.
/// A scratch justfile recipe that sleeps 10s proves it: the call must die at
/// ~2s (`ExecOutcome::TimedOut`), and the note must name the 2-second wall
/// actually applied, never "30 min".
#[cfg(not(windows))]
#[tokio::test]
async fn a_routed_short_timeout_wrapper_honours_its_own_wall_not_the_lane_wall() {
    let _l = env_lock().await;
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let ws = tempfile::TempDir::new().unwrap();
    std::fs::write(ws.path().join("justfile"), "slow:\n\tsleep 10\n").unwrap();
    let caveats = Caveats::top();

    let out = execute_tool_with_offload(
        "build_exec",
        &serde_json::json!({
            "argv": ["just", "slow"],
            "timeout_secs": 2,
        }),
        &ws.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None, // memory_source
        None, // permission_gate
        None, // exec_floor
        None, // git_tool
        None, // crew_runner
        None, // scratchpad_store
        None, // code_search
        None, // where_is
        None, // experience_store
        None, // step_ledger
        true, // tool_offload
        None, // spill_store
        None, // persona_tools
    )
    .await;

    // No elapsed-time assertion: had the 30 min lane wall applied, `sleep 10`
    // would have finished and the call would read ok:true, which the two
    // assertions below reject on content alone. The clock proved nothing the
    // outcome does not, and under load it failed on its own.
    if crate::confined_exec::kernel_fs_fence_available() {
        assert!(
            !super::tool_result_ok(&out),
            "a call killed by its own 2-second wall must not read ok:true; got: {out}"
        );
        assert!(
            out.contains("`timeout 2` honoured as this lane's wall (2s)"),
            "the note must name the 2-second wall actually applied, not the 30 min \
             lane wall; got: {out}"
        );
    }
}

/// A scratch crate whose `cargo check` genuinely FAILS: 20 distinct
/// undefined-identifier references, each its own compile error, so the
/// output comfortably exceeds any trim window this test uses. Offline, no
/// deps — `cargo check` never touches the network for a dependency-free
/// crate.
#[cfg(feature = "confine")]
#[cfg(not(windows))]
fn write_failing_scratch_crate(dir: &std::path::Path) {
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"scratch\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let body: String = (1..=20)
        .map(|i| format!("    let _ = UNDEFINED_VAR_{i};\n"))
        .collect();
    std::fs::write(dir.join("src/main.rs"), format!("fn main() {{\n{body}}}\n")).unwrap();
}

/// A scratch crate whose `cargo check` genuinely PASSES but still emits
/// substantial output: 10 unused-variable warnings (compiles clean, exit 0
/// — a warning is not a failure), each its own diagnostic block.
#[cfg(feature = "confine")]
#[cfg(not(windows))]
fn write_passing_scratch_crate(dir: &std::path::Path) {
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"scratch\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let body: String = (1..=10)
        .map(|i| format!("    let unused_var_{i} = {i};\n"))
        .collect();
    std::fs::write(dir.join("src/main.rs"), format!("fn main() {{\n{body}}}\n")).unwrap();
}

/// F23 / #2524 "tail-pipe-routes" (red first): the EXACT masking bug measured
/// in 2488-r9 — piping a build ONLY to cut output must never let `tail`'s own
/// (successful) exit code stand in for the build's. A FAILING build piped to
/// `tail` must still render as a failure, not `(exit 0)`.
///
/// Uses `cargo check`, not `just` — CI runners are not guaranteed to have
/// `just` on `PATH` (measured: PR #2549 CI failed both `just`-based
/// predecessors of these two tests with `exec "just" failed: No such file
/// or directory` on every runner). `cargo` is what CI always has; the
/// scratch-crate approach mirrors `routed_cargo_plus_stable_resolves_the_
/// toolchain_in_the_confined_lane` below. Verified with `just` absent from
/// `PATH` entirely (not merely unused), so neither test can secretly
/// depend on it.
// The build lane fail-closes on Windows: a network-denied build needs a kernel
// egress floor (Linux seccomp guard / macOS Seatbelt) that Windows lacks.
#[cfg(feature = "confine")]
#[cfg(not(windows))]
#[tokio::test]
async fn a_failing_build_piped_to_tail_still_reports_the_real_failure() {
    let _l = env_lock().await;
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let root = tempfile::TempDir::new().unwrap();
    write_failing_scratch_crate(root.path());
    let caveats = Caveats::top();

    let out = execute_tool(
        "run_command",
        &serde_json::json!({ "command": "cargo check 2>&1 | tail -10" }),
        &root.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;

    assert!(
        out.contains("error: command exited 1"),
        "the build's real failure must survive the pipe, never masked by \
         tail's own exit code: {out}"
    );
    assert!(
        out.contains("routed") && out.contains("confined build lane"),
        "the failing build must still have been ROUTED (not run in the \
         confined shell, where the pipe WOULD mask the exit code): {out}"
    );
    assert!(
        out.contains("output trimmed to the last 10 lines"),
        "must say the output was trimmed: {out}"
    );
    // Only the last 10 lines survive — rustc reports errors in source
    // order, so the LAST error (UNDEFINED_VAR_20) must survive the cut and
    // an early one (UNDEFINED_VAR_1) must not.
    assert!(out.contains("UNDEFINED_VAR_20"), "{out}");
    assert!(
        !out.contains("UNDEFINED_VAR_1`"),
        "only the last 10 lines should remain: {out}"
    );
}

/// A requested tail is a view of the captured build, not permission to discard
/// earlier diagnostics. Recover an omitted error through the normal spill API.
#[cfg(feature = "confine")]
#[cfg(not(windows))]
#[tokio::test]
async fn a_trimmed_build_retains_full_diagnostics_for_retrieval() {
    use crate::agentic::content_spill::{SessionSpillStore, SpillCid, SpillStore};
    use crate::agentic::memory_fetch::{execute_memory_fetch, StoreMemorySource};

    let _l = env_lock().await;
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let root = tempfile::TempDir::new().unwrap();
    write_failing_scratch_crate(root.path());
    let spill = SessionSpillStore::new([19u8; 16]);
    let out = execute_tool_with_collaborators(
        "run_command",
        &serde_json::json!({"command": "cargo check 2>&1 | tail -10; echo \"EXIT: $?\""}),
        &root.path().to_string_lossy(),
        false,
        20,
        &Caveats::top(),
        &mut NoMcp,
        ToolCollaborators {
            spill_store: Some(&spill),
            ..Default::default()
        },
        true,
        PromptDisposition::Act,
        None,
    )
    .await
    .unwrap()
    .unwrap();

    assert!(out.contains("error: command exited 1"), "{out}");
    assert!(out.contains("output trimmed to the last 10 lines"), "{out}");
    assert!(out.contains("UNDEFINED_VAR_20"), "{out}");
    assert!(
        !out.contains("UNDEFINED_VAR_1`"),
        "tail must stay selected: {out}"
    );
    let handle = out
        .split("spill:")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("trimmed build must expose the existing full-output retrieval handle");
    let cid = SpillCid::parse(handle).unwrap();
    let full = spill
        .fetch(&cid)
        .expect("retained build output")
        .redacted_text;
    assert!(
        full.contains("UNDEFINED_VAR_1`"),
        "first error was lost: {full}"
    );
    assert!(
        full.contains("UNDEFINED_VAR_20"),
        "last error was lost: {full}"
    );

    let source = StoreMemorySource::from_stores(None, None).with_spill_store(&spill);
    let recovered = execute_memory_fetch(
        &serde_json::json!({"address": format!("spill:{handle}"), "grep": "UNDEFINED_VAR_1`"}),
        &source,
        false,
        20,
    );
    assert!(recovered.contains("UNDEFINED_VAR_1`"), "{recovered}");
}

/// F27 (r14a evidence): the twin hazard to the `| tail` case above — a
/// trailing `; echo "EXIT: $?"` used to keep the whole command compound
/// (SHELL_META), so it ran un-routed in the confined shell, where `$?`
/// after `cargo check; echo "EXIT: $?"` is ALWAYS the shell's own exit
/// code (0), never cargo's. Stripping the echo (routing.rs) lets the
/// command route to the build lane instead, which reports cargo's REAL
/// exit code — a failure must still render as a failure, never masked by
/// the echo's synthetic success.
#[cfg(feature = "confine")]
#[cfg(not(windows))]
#[tokio::test]
async fn a_failing_build_with_a_trailing_exit_echo_still_reports_the_real_failure() {
    let _l = env_lock().await;
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let root = tempfile::TempDir::new().unwrap();
    write_failing_scratch_crate(root.path());
    let caveats = Caveats::top();

    let out = execute_tool(
        "run_command",
        &serde_json::json!({ "command": "cargo check 2>&1; echo \"EXIT: $?\"" }),
        &root.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;

    assert!(
        out.contains("error: command exited 1"),
        "the build's real failure must survive, never masked by the shell's \
         own $? (always 0 after `cmd; echo …$?…`): {out}"
    );
    assert!(
        out.contains("routed") && out.contains("confined build lane"),
        "must have been ROUTED (not run in the confined shell, where the \
         trailing echo WOULD have kept it compound and masked the exit \
         code): {out}"
    );
    // #2554 round 2: the model asked for an `EXIT: N` line and will not
    // find one — the note must say the echo was dropped and that the
    // lane's own exit code (above) is the real one, so a model grepping
    // its own output for `EXIT` does not re-run the call believing it
    // never answered.
    assert!(
        out.contains("a trailing exit-code `echo` was dropped"),
        "the routed note must say the echo was dropped: {out}"
    );
}

/// The passing twin: a build that genuinely passes, piped to `head`, keeps
/// its `Passed` outcome and the first N lines. See the failing test's doc
/// comment for why `cargo`, not `just`.
// The build lane fail-closes on Windows: a network-denied build needs a kernel
// egress floor (Linux seccomp guard / macOS Seatbelt) that Windows lacks.
#[cfg(feature = "confine")]
#[cfg(not(windows))]
#[tokio::test]
async fn a_passing_build_piped_to_head_keeps_the_pass_and_trims_to_the_first_lines() {
    let _l = env_lock().await;
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let root = tempfile::TempDir::new().unwrap();
    write_passing_scratch_crate(root.path());
    let caveats = Caveats::top();

    let out = execute_tool(
        "run_command",
        &serde_json::json!({ "command": "cargo check 2>&1 | head -5" }),
        &root.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;

    assert!(
        !out.contains("error: command exited"),
        "a genuinely passing build (warnings only, exit 0) must not be \
         reported as failed: {out}"
    );
    assert!(
        out.contains("output trimmed to the first 5 lines"),
        "must say the output was trimmed: {out}"
    );
    // rustc emits warnings in source order — the first (unused_var_1) must
    // survive the cut, the last (unused_var_10) must not.
    assert!(out.contains("unused_var_1`"), "{out}");
    assert!(
        !out.contains("unused_var_10"),
        "only the first 5 lines should remain: {out}"
    );
}

/// #2524 follow-up (F23 evidence): 2488-r9's own build-verifying command
/// carried `+stable`. Confirms EMPIRICALLY, not just by code inspection,
/// that rustup resolves it inside the confined build lane —
/// `build_tool_request` forwards `RUSTUP_HOME`/`CARGO_HOME` from the
/// OPERATOR's real environment (never the confined child's redirected
/// `HOME`), so a routed `cargo +stable check` must behave exactly as it
/// would from an ordinary shell, never report the toolchain missing.
// The build lane fail-closes on Windows: a network-denied build needs a kernel
// egress floor (Linux seccomp guard / macOS Seatbelt) that Windows lacks.
#[cfg(feature = "confine")]
#[cfg(not(windows))]
#[tokio::test]
async fn routed_cargo_plus_stable_resolves_the_toolchain_in_the_confined_lane() {
    let _l = env_lock().await;
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let root = tempfile::TempDir::new().unwrap();
    std::fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"scratch\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    let caveats = Caveats::top();

    let out = execute_tool(
        "run_command",
        &serde_json::json!({ "command": "cargo +stable check 2>&1 | tail -20" }),
        &root.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;

    assert!(
        out.contains("routed `cargo +stable check`") && out.contains("confined build lane"),
        "must have been routed with the toolchain selector kept in the argv: {out}"
    );
    assert!(
        !out.contains("toolchain") || !out.contains("is not installed"),
        "rustup must resolve +stable inside the confined lane's forwarded \
         RUSTUP_HOME/CARGO_HOME, not report it missing: {out}"
    );
    assert!(
        !out.contains("error: command exited"),
        "cargo +stable check on a trivial offline crate must actually \
         succeed in this environment: {out}"
    );
}

/// F24/PR1 (r10-r12 evidence, red first): almost every `run_command` began
/// with `cd <dir> && …` — the session's OWN workspace root, or a real
/// subdirectory (see `a_cd_prefixed_subdirectory_routes_and_says_so` below)
/// — which made every command compound and never routed at all. A routed
/// `cd <root> && cargo check` must run through the SAME build lane as a
/// bare `cargo check`; the workspace root resolves to `cwd="."`, so PR1's
/// routed-note clause (which names the folded directory) stays empty for
/// this case — nothing to say beyond the routed note itself.
// `write_passing_scratch_crate` (a real build-lane dispatch) is
// `#[cfg(not(windows))]`; see its own doc for why.
#[cfg(feature = "confine")]
#[cfg(not(windows))]
#[tokio::test]
async fn a_noop_cd_to_the_workspace_root_still_routes_and_says_so() {
    let _l = env_lock().await;
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let root = tempfile::TempDir::new().unwrap();
    write_passing_scratch_crate(root.path());
    let caveats = Caveats::top();
    let root_str = root.path().to_string_lossy();

    let out = execute_tool(
        "run_command",
        &serde_json::json!({ "command": format!("cd {root_str} && cargo check") }),
        &root_str,
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;

    assert!(
        out.contains("routed `cargo check`") && out.contains("confined build lane"),
        "the cd-prefixed call must still route, with the cd stripped from \
         the displayed argv: {out}"
    );
    assert!(
        !out.contains("cwd="),
        "the workspace root resolves to cwd=\".\" — nothing to name: {out}"
    );
    assert!(
        !out.contains("error: command exited"),
        "a genuinely passing build must not be reported as failed: {out}"
    );
}

/// PR1 (red first): a `cd <subdir> && cargo check` — not just the
/// workspace root — now routes too, and the routed note names WHICH
/// directory it actually ran in.
// `write_passing_scratch_crate` (a real build-lane dispatch) is
// `#[cfg(not(windows))]`; see its own doc for why.
#[cfg(feature = "confine")]
#[cfg(not(windows))]
#[tokio::test]
async fn a_cd_prefixed_subdirectory_routes_and_says_so() {
    let _l = env_lock().await;
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let root = tempfile::TempDir::new().unwrap();
    let sub = root.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    write_passing_scratch_crate(&sub);
    let caveats = Caveats::top();
    let root_str = root.path().to_string_lossy();

    let out = execute_tool(
        "run_command",
        &serde_json::json!({ "command": "cd sub && cargo check" }),
        &root_str,
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;

    assert!(
        out.contains("routed `cargo check`") && out.contains("confined build lane"),
        "the cd-prefixed subdirectory call must route too: {out}"
    );
    assert!(
        out.contains("cwd=sub"),
        "the routed note must name the folded directory: {out}"
    );
    assert!(
        !out.contains("error: command exited"),
        "a genuinely passing build must not be reported as failed: {out}"
    );
}

// ---------------------------------------------------------------------------
// F38 — lifecycle run of a build-tool command routes to the build lane
// ---------------------------------------------------------------------------

/// F38 (a): `lifecycle {"phase":"check"}` (no action, defaults to run) when
/// the resolved command starts with a build tool (cargo) must route to the
/// build lane and request Build authority — not fail in the run lane.
#[cfg(feature = "confine")]
#[cfg(not(windows))]
#[tokio::test]
async fn lifecycle_run_of_build_tool_requests_build_authority() {
    struct RecordingDenyGate {
        seen: Option<super::PermissionRequest>,
    }
    impl super::PermissionGate for RecordingDenyGate {
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask(&mut self, requests: &[super::PermissionRequest]) -> super::PermissionDecision {
            self.seen = requests.first().cloned();
            super::PermissionDecision::Deny
        }
        fn ask_question(&mut self, _question: &str) -> HumanQuestionOutcome {
            HumanQuestionOutcome::Cancelled
        }
    }

    let _l = env_lock().await;
    let _route_on = EnvVar::unset("NEWT_NO_ROUTE");
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let ws = tempfile::TempDir::new().unwrap();
    // Cargo.toml triggers the `rust` pack: check = "cargo fmt -- --check && cargo test"
    std::fs::write(
        ws.path().join("Cargo.toml"),
        "[package]\nname = \"dummy\"\n",
    )
    .unwrap();
    let caveats = caveats_no_exec(ws.path());
    let mut gate = RecordingDenyGate { seen: None };
    let out = execute_tool(
        "lifecycle",
        &serde_json::json!({"phase": "check"}),
        &ws.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        Some(&mut gate),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;

    let request = gate
        .seen
        .expect("lifecycle run of a build-tool command must consult the build-authority gate");
    assert_eq!(
        request.kind,
        super::DenialKind::Build,
        "must request Build authority, not exec/fs; got: {:?}",
        request.kind
    );
    assert!(
        out.contains("build authority") || out.contains("capability denied"),
        "result must name build authority, not 'just isn't available'; got: {out}"
    );
    assert!(
        !out.contains("isn't available") && !out.contains("Unavailable"),
        "must not fail in the run lane; got: {out}"
    );
}

/// F38 (c): `lifecycle {"phase":"check"}` when the resolved command is NOT a
/// build tool (e.g. pytest) must NOT route to the build lane — it stays on
/// the run-lane path with escalation.
#[cfg(not(windows))]
#[tokio::test]
async fn lifecycle_run_of_non_build_tool_does_not_request_build_authority() {
    struct RecordingDenyGate {
        seen: Option<super::PermissionRequest>,
    }
    impl super::PermissionGate for RecordingDenyGate {
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask(&mut self, requests: &[super::PermissionRequest]) -> super::PermissionDecision {
            self.seen = requests.first().cloned();
            super::PermissionDecision::Deny
        }
        fn ask_question(&mut self, _question: &str) -> HumanQuestionOutcome {
            HumanQuestionOutcome::Cancelled
        }
    }

    let _l = env_lock().await;
    let _route_on = EnvVar::unset("NEWT_NO_ROUTE");
    let _ocap_off = EnvVar::unset("NEWT_DISABLE_OCAP");
    let ws = tempfile::TempDir::new().unwrap();
    // pyproject.toml triggers the `python` pack: check = "pytest -x"
    std::fs::write(
        ws.path().join("pyproject.toml"),
        "[project]\nname = \"dummy\"\n",
    )
    .unwrap();
    let caveats = caveats_no_exec(ws.path());
    let mut gate = RecordingDenyGate { seen: None };
    let _out = execute_tool(
        "lifecycle",
        &serde_json::json!({"phase": "check"}),
        &ws.path().to_string_lossy(),
        false,
        20,
        &caveats,
        &mut NoMcp,
        None,
        None,
        None,
        None,
        Some(&mut gate),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await;

    let has_build_request = gate
        .seen
        .as_ref()
        .is_some_and(|r| r.kind == super::DenialKind::Build);
    assert!(
        !has_build_request,
        "a non-build-tool lifecycle run must NOT route to the build lane; \
         gate saw: {:?}",
        gate.seen
    );
}

/// Grounds `confined_exec::developer_exec_twins` against a REAL confined
/// `python3` under a restricted exec grant. A live ornith-1.5-35b refactor run
/// had `python3` granted by name, yet the shell resolved the `/usr/bin` xcrun
/// shim (Seatbelt denied the Xcode binary its PATH put first), and the shim
/// failed with `You can set the path to the Xcode folder using
/// /usr/bin/xcode-select -switch`. Library tests run the safe-subset engine
/// (see `bridle_registry`), so this covers the exec fence, not brush's lookup.
#[cfg(all(target_os = "macos", feature = "confine"))]
#[tokio::test]
#[serial_test::serial]
async fn confined_python3_runs_on_macos() {
    let _l = env_lock().await;
    let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
    let _full = EnvVar::unset("NEWT_FULL_ACCESS");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = Caveats {
        exec: Scope::only(["python3".to_string()]),
        // Exercise the executable fence; macOS cannot admit restricted networking.
        net: Scope::All,
        ..caveats_no_exec(ws.path())
    };
    let out = run_tool(
        "run_command",
        serde_json::json!({"command": "python3 -c 'print(40 + 2)'"}),
        ws.path(),
        &caveats,
    )
    .await;
    assert!(out.contains("42"), "{out}");
}

/// Grounds `confined_exec::exec_grant_companions` against a REAL confined
/// framework Python reached through a venv-style symlink, the `--venv` shape.
/// A live session granted `.venv/bin/python` (linked to Homebrew's framework
/// `python3.15`); the grant admitted the launcher, but the launcher re-spawns
/// `Python.app/Contents/MacOS/Python`, which the kernel refused:
/// `posix_spawn: …/Python: Undefined error: 0`. Skips, saying so, on a host
/// with no framework Python, because there is nothing to ground there.
#[cfg(all(target_os = "macos", feature = "confine"))]
#[tokio::test]
#[serial_test::serial]
async fn confined_venv_framework_python_runs_on_macos() {
    let Some(launcher) = host_framework_python() else {
        eprintln!("skipped: no framework Python launcher on this host");
        return;
    };
    let _l = env_lock().await;
    let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
    let _full = EnvVar::unset("NEWT_FULL_ACCESS");
    let ws = tempfile::TempDir::new().unwrap();
    let ws_root = ws.path().canonicalize().unwrap();
    let bin = ws_root.join(".venv/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let python = bin.join("python");
    std::os::unix::fs::symlink(&launcher, &python).unwrap();
    let caveats = Caveats {
        exec: Scope::only([python.to_string_lossy().into_owned()]),
        // Exercise the executable fence; macOS cannot admit restricted networking.
        net: Scope::All,
        ..caveats_no_exec(&ws_root)
    };
    // The absolute spelling: the leash matches the typed path against the
    // grant, and this test grounds the KERNEL fence behind it.
    let command = format!("{} -I -c 'print(40 + 2)'", python.display());
    let out = run_tool(
        "run_command",
        serde_json::json!({ "command": command }),
        &ws_root,
        &caveats,
    )
    .await;
    assert!(out.contains("42"), "launcher {}: {out}", launcher.display());
}

/// A framework `Versions/<v>/bin/python3.<n>` launcher whose bundle companion
/// exists: Homebrew's, then python.org's.
#[cfg(all(target_os = "macos", feature = "confine"))]
fn host_framework_python() -> Option<std::path::PathBuf> {
    let homebrew = ["/opt/homebrew/opt", "/usr/local/opt"]
        .into_iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("python@3"))
        .filter_map(|entry| std::fs::read_dir(entry.path().join("bin")).ok())
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        // Not `pip3.N`, `pydoc3.N` or `python3.N-config`: scripts beside the
        // launcher in the same framework `bin`.
        .filter(|path| {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            name.is_some_and(|n| {
                n.strip_prefix("python3.")
                    .is_some_and(|minor| minor.bytes().all(|b| b.is_ascii_digit()))
            })
        });
    let python_org = std::fs::read_dir("/Library/Frameworks/Python.framework/Versions")
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join("bin/python3"));
    homebrew.chain(python_org).find_map(|candidate| {
        let real = candidate.canonicalize().ok()?;
        let version = real.parent()?.parent()?;
        let framework_launcher = real.to_string_lossy().contains(".framework/Versions/")
            && version
                .join("Resources/Python.app/Contents/MacOS/Python")
                .is_file();
        framework_launcher.then_some(real)
    })
}

/// Grounds `git_hardening::sandbox_git_env` against a REAL confined `git`. A
/// live ornith-1.5-35b run's `git status` died with `unable to access
/// '~/.gitconfig': Operation not permitted`, because git read the operator's
/// global config and the fence refused it.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
#[cfg(feature = "confine")]
async fn confined_git_ignores_ambient_config_and_carries_the_agent_identity() {
    let _l = env_lock().await;
    let _ocap = EnvVar::unset("NEWT_DISABLE_OCAP");
    let _full = EnvVar::unset("NEWT_FULL_ACCESS");
    let ws = tempfile::TempDir::new().unwrap();
    let caveats = Caveats {
        exec: Scope::only(["git".to_string()]),
        // Exercise Git identity/config isolation without an unsupported net floor.
        #[cfg(target_os = "macos")]
        net: Scope::All,
        ..caveats_no_exec(ws.path())
    };
    let out = run_tool(
        "run_command",
        serde_json::json!({"command": "git init -q && git status --short && git config user.email"}),
        ws.path(),
        &caveats,
    )
    .await;
    assert!(!out.contains("unable to access"), "{out}");
    let identity = crate::AgentIdentity::resolve().unwrap_or_default();
    assert!(out.contains(&identity.email), "{out}");
}

/// #2796: host Bash and fallback sh discover tools even with no external which.
#[cfg(unix)]
#[tokio::test]
async fn which_2796_ambient_host_routes() {
    let _guard = env_lock().await;
    use super::shell::{host_shell_command, ShellRoute};
    let root = tempfile::tempdir().unwrap();
    for fallback in [false, true] {
        let mut command = host_shell_command(
            ShellRoute::BashSh,
            fallback,
            "PATH=; which printf && ! which missing_2796",
            root.path().to_str().unwrap(),
        )
        .unwrap();
        let out = command.output().await.unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"printf\n");
    }
}
