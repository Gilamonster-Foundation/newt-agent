//! Conversation ownership and platform-specific process-liveness probes.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use super::{validate_record_id, ConversationStore};

/// Floor the difference, not the individual clocks. Missing readings, an
/// impossible ordering, or an unrepresentable epoch leave identity unknown.
#[cfg(any(target_os = "linux", test))]
pub(super) fn boot_epoch(
    realtime: Option<std::time::Duration>,
    boottime: Option<std::time::Duration>,
) -> Option<i64> {
    i64::try_from(realtime?.checked_sub(boottime?)?.as_secs()).ok()
}

/// Compare foreign kernel locators, without minting a new content identity or
/// changing the schema. Old unqualified rows are foreign to a qualified owner
/// and remain subject to the existing liveness check before reclamation.
/// Only the kernel's exact initial PID namespace link is exempt. An unreadable
/// link preserves the existing coordinate; no namespace distinction is claimed.
#[cfg(any(target_os = "linux", test))]
pub(super) fn owner_coordinate(boot_id: &str, ns_link: Option<&str>) -> String {
    match ns_link {
        Some(link) if link != "pid:[4026531836]" => format!("{boot_id};{link}"),
        _ => boot_id.to_owned(),
    }
}

/// A `live_owners` row (#1030) — a process that has a conversation open —
/// handed to the [`LivenessFn`] to decide whether it is still LIVE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredOwner {
    /// Hostname of the owning process's machine.
    pub host: String,
    /// Kernel boot coordinate, qualified by the PID namespace on Linux outside
    /// the initial namespace. Other boots/namespaces use heartbeat freshness.
    pub boot_id: String,
    /// OS process id of the owner.
    pub pid: i64,
    /// The owner's writer fingerprint. Shared per machine (from `identity.pem`),
    /// so it is NOT a process-unique key — stored for provenance, not identity.
    pub writer_fingerprint: String,
    /// Claim-clock tick of the owner's last heartbeat — the freshness signal a
    /// cross-host / post-reboot liveness check falls back to.
    pub heartbeat_tick: i64,
}

/// The outcome of [`ConversationStore::claim`] (#1030 collision fix).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOutcome {
    /// This process now owns the conversation — a fresh claim, a re-affirmation
    /// of its own claim, or a reclaim of a stale (crashed/rebooted) owner.
    Claimed,
    /// A DIFFERENT, LIVE process owns it. The fields drive an honest message
    /// ("open in another newt, pid N on host H"); the caller must NOT attach.
    HeldBy { host: String, pid: i64 },
}

impl ConversationStore {
    /// #1030 collision fix: attempt to become the SINGLE live owner of `id`.
    /// Atomic (`BEGIN IMMEDIATE`): if the conversation is unclaimed, or its
    /// claim is our own, or its claim is STALE (the owner is not live — a
    /// crashed or rebooted process), this process takes ownership and returns
    /// [`Claimed`](ClaimOutcome::Claimed). If a DIFFERENT, LIVE process owns it,
    /// returns [`HeldBy`](ClaimOutcome::HeldBy) and writes nothing — the caller
    /// must not attach (attaching is exactly the turn-interleaving bug #1030
    /// fixes). Identity is `host`+`boot_id`+`pid`, never the (machine-shared)
    /// writer fingerprint.
    pub fn claim(&self, id: &str) -> anyhow::Result<ClaimOutcome> {
        // NOT `resolve_id`: a session claims its freshly-minted id at startup,
        // BEFORE the conversation row is lazily created on the first turn.
        // `live_owners` is keyed by the (globally-unique) conversation id with
        // no FK, so the exact id is all that is needed.
        validate_record_id(id)?;
        let now = (self.claim_clock)();
        let conn = self.lock_conn();
        let tx = rusqlite::Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)?;
        let existing = live_owner_row(&tx, id)?;
        if let Some(owner) = &existing {
            if !self.owns_claim(owner) && (self.liveness)(owner, now) {
                return Ok(ClaimOutcome::HeldBy {
                    host: owner.host.clone(),
                    pid: owner.pid,
                });
            }
            // Ours, or a stale remnant of a dead session → fall through and take it.
        }
        tx.execute(
            "INSERT OR REPLACE INTO live_owners
               (conversation_id, host, boot_id, pid, writer_fingerprint, heartbeat_tick)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                id,
                self.host,
                self.boot_id,
                self.pid,
                self.writer_fingerprint,
                now
            ],
        )?;
        tx.commit()?;
        Ok(ClaimOutcome::Claimed)
    }

    /// Release THIS process's claim on `id` (best-effort). Only deletes a claim
    /// this exact process holds (`host`+`boot_id`+`pid`), so it can never free
    /// another live session's conversation. Called on clean exit / conversation
    /// switch; a crash simply leaves a stale claim the next [`claim`](Self::claim)
    /// reclaims. A missing / foreign id is a silent no-op.
    pub fn release(&self, id: &str) -> anyhow::Result<()> {
        let conn = self.lock_conn();
        conn.execute(
            "DELETE FROM live_owners
              WHERE conversation_id = ?1 AND host = ?2 AND boot_id = ?3 AND pid = ?4",
            rusqlite::params![id, self.host, self.boot_id, self.pid],
        )?;
        Ok(())
    }

    /// Refresh THIS process's heartbeat on `id` — the freshness signal a
    /// cross-host / post-reboot liveness check reads. Cheap; meant to piggyback
    /// the per-turn save. No-op if this process does not hold the claim.
    pub fn heartbeat(&self, id: &str) -> anyhow::Result<()> {
        let now = (self.claim_clock)();
        let conn = self.lock_conn();
        conn.execute(
            "UPDATE live_owners SET heartbeat_tick = ?2
              WHERE conversation_id = ?1 AND host = ?3 AND boot_id = ?4 AND pid = ?5",
            rusqlite::params![id, now, self.host, self.boot_id, self.pid],
        )?;
        Ok(())
    }

    /// The raw `live_owners` row for `id`, WITHOUT a liveness judgement — `None`
    /// when unclaimed. `/resume` pairs this with [`is_owner_live`](Self::is_owner_live)
    /// to render each conversation's ● live / ○ open marker.
    pub fn live_owner(&self, id: &str) -> anyhow::Result<Option<StoredOwner>> {
        let conn = self.lock_conn();
        live_owner_row(&conn, id)
    }

    /// Does this exact process hold the claim? A live owner on a different
    /// host or boot can have the same numeric process id.
    #[must_use]
    pub fn owns_claim(&self, owner: &StoredOwner) -> bool {
        owner.host == self.host && owner.boot_id == self.boot_id && owner.pid == self.pid
    }

    /// Whether `owner` is a running process right now, per the store's (injected)
    /// liveness oracle — the SAME judgement [`claim`](Self::claim) uses, exposed
    /// so `/resume` renders a consistent marker.
    #[must_use]
    pub fn is_owner_live(&self, owner: &StoredOwner) -> bool {
        (self.liveness)(owner, (self.claim_clock)())
    }
}

/// Liveness oracle: is `owner` still a running process, as of `now`? Injectable
/// (like the claim clock) so the unit tier is fully mocked — the production
/// [`system_liveness`] touches the OS (pid probe + boot id); a test double
/// decides from the row alone. A plain `fn`, so it carries no captured state.
pub type LivenessFn = fn(owner: &StoredOwner, now: i64) -> bool;

/// A held conversation whose owner's last heartbeat is older than this is
/// treated as stale (reclaimable) — but ONLY on the fallback path where the pid
/// probe is not authoritative (another host, boot, or PID namespace).
/// One hour: comfortably longer than the gap between a live session's per-turn
/// heartbeats, short enough that a genuinely dead cross-host session frees its
/// conversation the same day.
const LIVENESS_STALE_AFTER_NANOS: i64 = 3_600 * 1_000_000_000;

/// The production [`LivenessFn`]. Same machine, boot and PID namespace: the pid
/// probe is authoritative. Otherwise the stored pid is meaningless locally;
/// fall back to heartbeat freshness.
pub(super) fn system_liveness(owner: &StoredOwner, now: i64) -> bool {
    let (host, boot_id) = current_host_boot();
    if owner.host == host && owner.boot_id == boot_id {
        // #1721: pid EXISTENCE is not pid IDENTITY. `pid_max` is commonly ~4M
        // and wraps within hours on a busy machine, so an unrelated process can
        // inherit a dead owner's pid — and the claim would then be judged live
        // forever, wedging the conversation as permanently HeldBy.
        return pid_is_alive(owner.pid)
            && pid_identity_matches(pid_start_unix_nanos(owner.pid), owner.heartbeat_tick);
    }
    now.saturating_sub(owner.heartbeat_tick) < LIVENESS_STALE_AFTER_NANOS
}

/// Does the process now holding `owner.pid` look like the owner that claimed it?
///
/// The owner heartbeats for as long as it runs, so its start time is necessarily
/// EARLIER than its own last heartbeat. A process that started AFTER that
/// heartbeat therefore cannot be the owner — it inherited the pid after a wrap.
///
/// Deliberately NOT a heartbeat-staleness test: a live session can legitimately
/// go a long time between heartbeats (a single long turn), and reclaiming it
/// would reintroduce the #1030 turn-interleaving bug. This compares identity,
/// not freshness, so it never reclaims a running owner however slow it is.
///
/// `None` (start time unreadable — non-Linux, permissions, or a pid that exited
/// mid-probe) fails CLOSED as "still the owner": reclamation requires positive
/// proof of reuse, never the absence of evidence.
pub(super) fn pid_identity_matches(started_at: Option<i64>, heartbeat_tick: i64) -> bool {
    started_at.is_none_or(|started| started <= heartbeat_tick)
}

/// Unix-epoch nanos at which the process holding `pid` started, for comparison
/// against a `live_owners.heartbeat_tick` (also unix nanos, see
/// [`now_claim_nanos`](super::now_claim_nanos)). `/proc/<pid>/stat` field 22 is the start time in clock
/// ticks since boot. REALTIME minus BOOTTIME rebases it onto the wall clock
/// without depending on the global `/proc/stat` (absent from `subset=pid`).
///
/// Second-granularity truncation biases the result EARLIER, which is the
/// fail-closed direction: an under-estimate can only make an impostor look like
/// the owner, never make the owner look like an impostor.
#[cfg(target_os = "linux")]
pub(super) fn pid_start_unix_nanos(pid: i64) -> Option<i64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `comm` (field 2) is parenthesised and may itself contain spaces and
    // parens, so fields are counted from AFTER its closing paren: the first
    // token there is field 3, making `starttime` (field 22) index 19.
    let after_comm = stat.rsplit_once(')')?.1;
    let start_ticks: i64 = after_comm.split_whitespace().nth(19)?.parse().ok()?;

    // SAFETY: `sysconf` only reads a system constant.
    let ticks_per_sec = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks_per_sec <= 0 {
        return None;
    }

    // Read REALTIME first: elapsed sampling time biases the epoch earlier,
    // never toward incorrectly reclaiming a live owner's conversation.
    let realtime = kernel_clock(libc::CLOCK_REALTIME);
    let boottime = kernel_clock(libc::CLOCK_BOOTTIME);
    let btime_secs = boot_epoch(realtime, boottime)?;

    btime_secs
        .checked_add(start_ticks / ticks_per_sec)?
        .checked_mul(1_000_000_000)
}

#[cfg(target_os = "linux")]
pub(super) fn kernel_clock(id: libc::clockid_t) -> Option<std::time::Duration> {
    let mut value = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes only to the valid timespec; invalid clock
    // IDs fail below. Successful readings have normalized nanoseconds.
    if unsafe { libc::clock_gettime(id, &mut value) } != 0 {
        return None;
    }
    Some(std::time::Duration::new(
        value.tv_sec.try_into().ok()?,
        value.tv_nsec.try_into().ok()?,
    ))
}

/// Non-Linux fallback: no portable start-time probe, so identity is unknown and
/// [`pid_identity_matches`] fails closed to today's pid-existence behavior.
#[cfg(not(target_os = "linux"))]
fn pid_start_unix_nanos(_pid: i64) -> Option<i64> {
    None
}

/// Is `pid` a currently-running process? `kill(pid, 0)` delivers no signal but
/// performs the existence + permission check: `0` = alive; `EPERM` = alive but
/// owned by another user (still alive); `ESRCH` = gone.
#[cfg(unix)]
pub(crate) fn pid_is_alive(pid: i64) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: `kill` with signal 0 only probes a pid; it never delivers a signal.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(any(windows, test))]
pub(super) fn wait_probe_reports_live_or_unknown(result: u32, wait_object_0: u32) -> bool {
    // Reclamation must fail closed. Only a signalled process handle proves the
    // process exited; timeout means live, while WAIT_FAILED/unknown means the
    // probe could not establish death.
    result != wait_object_0
}

#[cfg(any(windows, test))]
pub(super) fn open_process_failure_reports_live_or_unknown(
    raw_error: Option<i32>,
    error_invalid_parameter: i32,
) -> bool {
    // `ERROR_INVALID_PARAMETER` is Windows' absent-pid result. Every other
    // failure is inconclusive and must block stale-lock reclamation.
    raw_error != Some(error_invalid_parameter)
}

/// Windows analogue of the `kill(pid, 0)` probe above. `OpenProcess` obtains a
/// query handle, but a retained handle can still refer to an exited process, so
/// only a signalled zero-time wait proves exit. Timeout means live; an unknown
/// wait result fails closed as potentially live rather than permitting reclaim.
/// Only `ERROR_INVALID_PARAMETER` proves the pid absent when opening fails;
/// access denial and every unknown/transient failure remain potentially live.
#[cfg(windows)]
pub(crate) fn pid_is_alive(pid: i64) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let Ok(pid) = u32::try_from(pid) else {
        return false;
    };
    if pid == 0 {
        return false;
    }
    // SAFETY: `OpenProcess` only queries a handle; it takes no action on the
    // target process.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return open_process_failure_reports_live_or_unknown(
            std::io::Error::last_os_error().raw_os_error(),
            ERROR_INVALID_PARAMETER as i32,
        );
    }
    // SAFETY: `handle` is a valid process handle and the zero timeout makes
    // this a non-blocking state probe.
    let wait_result = unsafe { WaitForSingleObject(handle, 0) };
    let running = wait_probe_reports_live_or_unknown(wait_result, WAIT_OBJECT_0);
    // SAFETY: `handle` was returned by `OpenProcess` and is not used again.
    unsafe { CloseHandle(handle) };
    running
}

/// This process's `(hostname, boot coordinate)`. Linux qualifies non-initial
/// PID namespaces when their link is readable. Off-Linux the existing
/// `("localhost", "")` fallback leaves pid existence as the local signal.
pub(super) fn current_host_boot() -> (String, String) {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".to_string());
    let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    #[cfg(target_os = "linux")]
    let boot_id = {
        let namespace = std::fs::read_link("/proc/self/ns/pid").ok();
        owner_coordinate(
            &boot_id,
            namespace.as_deref().and_then(std::path::Path::to_str),
        )
    };
    (host, boot_id)
}

/// Read a raw `live_owners` row (no liveness judgement). Shared by `claim`
/// (inside its `BEGIN IMMEDIATE` txn) and `live_owner`.
pub(super) fn live_owner_row(
    conn: &Connection,
    conversation_id: &str,
) -> anyhow::Result<Option<StoredOwner>> {
    conn.query_row(
        "SELECT host, boot_id, pid, writer_fingerprint, heartbeat_tick
           FROM live_owners WHERE conversation_id = ?1",
        rusqlite::params![conversation_id],
        |row| {
            Ok(StoredOwner {
                host: row.get(0)?,
                boot_id: row.get(1)?,
                pid: row.get(2)?,
                writer_fingerprint: row.get(3)?,
                heartbeat_tick: row.get(4)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}
