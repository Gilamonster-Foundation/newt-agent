//! `/ocap audit` through the REAL gate (#3684): most tests remove a row
//! through the audit, then ask the real gate, answering any prompt with a
//! scripted choice, and count the prompts. A removal that leaves authority in
//! force shows as zero prompts, whatever a helper predicate says. The rest
//! check the audit's other parts directly: the listing, notes and result
//! lines, the file it reads, its journal and backup, and its refusals.

use super::workflow::review_session_grants;
use super::*;
use crate::ocap_audit::{self, AuditRow};
#[cfg(unix)]
use newt_core::ocap_store::{load_store, sign_approves, PolicyFile};
#[cfg(unix)]
use newt_policy::caveats::CaveatsExt as _;
use newt_policy::caveats::{Caveats, CountBound, Scope};
use newt_policy::{DenialKind, PermissionGate as _, PermissionRequest};
use std::cell::Cell;
use std::path::{Path, PathBuf};

pub(super) fn open_caveats() -> Caveats {
    Caveats {
        fs_read: Scope::All,
        fs_write: Scope::All,
        exec: Scope::All,
        net: Scope::All,
        max_calls: CountBound::Unlimited,
        valid_for_generation: Scope::All,
    }
}

/// `(temp dir, config.toml path, root key path)`; never `~/.newt`.
pub(super) fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::TempDir::new().unwrap();
    let config = dir.path().join("config.toml");
    let key_path = dir.path().join("identity.pem");
    agent_mesh_protocol::UserKey::generate()
        .save(&key_path)
        .unwrap();
    (dir, config, key_path)
}

pub(super) fn request(kind: DenialKind, target: &str) -> PermissionRequest {
    PermissionRequest {
        tool: match kind {
            DenialKind::Exec => "run_command",
            DenialKind::FsRead => "read_file",
            DenialKind::FsWrite => "write_file",
            _ => "http_fetch",
        }
        .to_string(),
        kind,
        target: target.to_string(),
        reason: "not within the granted authority".to_string(),
        harness_bound: false,
    }
}

/// Ask once, answering any prompt with `choice`; returns `(prompts, allowed)`.
pub(super) fn ask(
    state: &mut PermissionPromptState,
    config: &Path,
    key_path: &Path,
    choice: PromptChoice,
    req: &PermissionRequest,
) -> (usize, bool) {
    let prompts = Cell::new(0);
    let mut script = vec![choice].into_iter();
    state
        .ocap_policy_config
        .get_or_insert_with(|| config.to_path_buf());
    let decision = PromptPermissionGate {
        pending_command_retries: Default::default(),
        state,
        base: open_caveats(),
        key_path: Some(key_path.to_path_buf()),
        conversation_id: "ocap-audit-gate".to_string(),
        log_path: None,
        denials_path: None,
        config_path: Some(config.to_path_buf()),
        preset_clamp: None,
        delegation: None,
        danger: danger::DangerTable::builtin(),
        color: false,
        verbose: false,
        authorization_prompts_enabled: true,
        web_decision_timeout: Duration::from_secs(2),
        cancel: None,
        exit: None,
        ask_surface: None,
        #[cfg(feature = "rich-tui")]
        open_panel: None,
        ask_human: |_w: &PromptWindow, _d: &SurfaceInteraction| {
            prompts.set(prompts.get() + 1);
            script.next().expect("prompted more than once")
        },
    }
    .ask(std::slice::from_ref(req));
    (
        prompts.get(),
        matches!(decision, newt_policy::PermissionDecision::Allow(_)),
    )
}

/// The next request after a removal: a prompt is answered Deny.
pub(super) fn next(
    state: &mut PermissionPromptState,
    config: &Path,
    key: &Path,
    kind: DenialKind,
    target: &str,
) -> usize {
    ask(
        state,
        config,
        key,
        PromptChoice::Deny,
        &request(kind, target),
    )
    .0
}

pub(super) fn approve_text(config: &Path) -> String {
    std::fs::read_to_string(config.with_file_name("ocap").join("approve.toml")).unwrap_or_default()
}

/// Every target left in the file (not a substring search: signatures are base64).
#[cfg(unix)]
pub(super) fn file_targets(config: &Path) -> Vec<String> {
    let file = PolicyFile::parse(&approve_text(config)).unwrap();
    let exec = file.exec.iter().map(|e| e.target.clone());
    let fs = file.fs.iter().map(|e| e.path.clone());
    exec.chain(fs)
        .chain(file.net.iter().map(|e| e.host.clone()))
        .collect()
}

pub(super) fn rows(state: &PermissionPromptState, config: &Path) -> Vec<AuditRow> {
    ocap_audit::rows(state, &approve_text(config)).unwrap()
}

pub(super) fn remove(state: &mut PermissionPromptState, config: &Path, row: &AuditRow) -> String {
    remove_running(state, config, row, (false, false))
}

/// Remove `row` while `(stdio MCP server, /flock member)` are running, the way
/// chat's `/ocap audit` does, over a session base that grants nothing.
pub(super) fn remove_running(
    state: &mut PermissionPromptState,
    config: &Path,
    row: &AuditRow,
    (mcp_stdio, flock): (bool, bool),
) -> String {
    state.ocap_policy_config = Some(config.to_path_buf());
    remove_via(
        state,
        &approve_text(config),
        row,
        None,
        ocap_audit::holders(mcp_stdio, flock),
    )
    .unwrap()
}

/// For a removal that must not reach the saved grants.
pub(super) fn no_store() -> ocap_audit::SavedStore<'static> {
    ocap_audit::SavedStore {
        config: None,
        key: None,
        workspace: Path::new("/nonexistent"),
    }
}

/// `ocap_audit::remove` over a session base that grants nothing.
pub(super) fn remove_via(
    state: &mut PermissionPromptState,
    reviewed: &str,
    row: &AuditRow,
    journal: Option<&ocap_audit::Journal<'_>>,
    holders: Option<ocap_audit::Holders>,
) -> Result<String, String> {
    let base = Caveats {
        fs_read: Scope::only(Vec::<String>::new()),
        fs_write: Scope::only(Vec::<String>::new()),
        exec: Scope::only(Vec::<String>::new()),
        net: Scope::only(Vec::<String>::new()),
        ..Caveats::top()
    };
    let session = ocap_audit::Session {
        holders,
        base: &base,
        ceiling: None,
        saved: no_store(),
    };
    ocap_audit::remove(state, reviewed, row, journal, &session)
}

pub(super) fn row_with(rows: &[AuditRow], label: &str) -> AuditRow {
    rows.iter()
        .find(|r| r.label().contains(label))
        .unwrap_or_else(|| panic!("no row {label:?} in {rows:?}"))
        .clone()
}

#[cfg(unix)]
pub(super) fn durable_row(rows: &[AuditRow]) -> AuditRow {
    rows.iter()
        .find(|r| matches!(r, AuditRow::Durable { .. }))
        .unwrap_or_else(|| panic!("no durable row in {rows:?}"))
        .clone()
}

/// #3684 (the issue's own case): "Allow permanently" answered in THIS session,
/// then the durable row removed. The next request must prompt exactly once.
#[cfg(unix)]
fn permanent_then_remove(kind: DenialKind, target: &str) {
    let (_dir, config, key) = fixture();
    let mut state = PermissionPromptState::default();
    let req = request(kind, target);
    let (asked, allowed) = ask(
        &mut state,
        &config,
        &key,
        PromptChoice::AllowPermanent,
        &req,
    );
    assert!(allowed && asked == 1);
    assert_eq!(state.decisions.last().unwrap().scope, "permanent");
    assert_eq!(next(&mut state, &config, &key, kind, target), 0);
    let listed = rows(&state, &config);
    assert_eq!(listed.len(), 1, "one answer, one row: {listed:?}");
    let message = remove(&mut state, &config, &durable_row(&listed));
    assert!(message.contains("Removed"), "{message}");
    assert_eq!(
        next(&mut state, &config, &key, kind, target),
        1,
        "the removed approval still runs with no prompt"
    );
    assert!(!file_targets(&config).iter().any(|t| t == target));
}

#[cfg(unix)]
#[test]
fn allow_permanently_then_remove_the_durable_exec_row_prompts_again() {
    permanent_then_remove(DenialKind::Exec, "jq");
}

#[cfg(unix)]
#[test]
fn allow_permanently_then_remove_the_durable_fs_rw_row_prompts_again() {
    permanent_then_remove(DenialKind::FsWrite, "/srv/data");
}

#[cfg(unix)]
#[test]
fn allow_permanently_then_remove_the_durable_net_row_prompts_again() {
    permanent_then_remove(DenialKind::Net, "example.org");
}

/// #3684: "Session allow", then `/permissions save` (the `.age` promotion),
/// then the session row removed: no prompt-free path may remain, in the
/// session, and a later save must not bring it back.
fn session_allow_saved_then_remove(kind: DenialKind, target: &str) {
    let (_dir, config, key) = fixture();
    let mut state = PermissionPromptState::default();
    let req = request(kind, target);
    let (asked, allowed) = ask(&mut state, &config, &key, PromptChoice::AllowSession, &req);
    assert!(allowed && asked == 1);
    let yes = |_: &SurfaceInteraction| HumanQuestionOutcome::Answer("yes".into());
    // Stands in for `durable_grants::merge`: the workspace's whole saved set.
    let saved_before: newt_core::durable_grants::GrantSet =
        [(DenialKind::Net, "saved.example".to_string())]
            .into_iter()
            .collect();
    let merge = |snapshot: &newt_core::durable_grants::GrantSet| {
        let mut merged = saved_before.clone();
        merged.extend(snapshot.iter().cloned());
        Ok(merged)
    };
    assert_eq!(
        review_session_grants(&mut state, None, None, &yes, merge).unwrap(),
        1
    );
    let listed = rows(&state, &config);
    let message = remove(&mut state, &config, &row_with(&listed, target));
    assert!(message.contains("Removed"), "{message}");
    assert_eq!(
        next(&mut state, &config, &key, kind, target),
        1,
        "the removed session allow still runs with no prompt"
    );
    // A later save of an unrelated allow must not re-add the removed one.
    let other = request(DenialKind::Exec, "wc");
    assert_eq!(
        ask(
            &mut state,
            &config,
            &key,
            PromptChoice::AllowSession,
            &other
        )
        .0,
        1
    );
    review_session_grants(&mut state, None, None, &yes, |snapshot| {
        let mut merged = saved_before.clone();
        merged.extend(snapshot.iter().cloned());
        merged.insert((kind, target.to_string()));
        Ok(merged)
    })
    .unwrap();
    assert_eq!(
        next(&mut state, &config, &key, kind, target),
        1,
        "a later /permissions save re-added the removed approval"
    );
}

#[test]
fn session_allow_saved_then_remove_the_session_exec_row_prompts_again() {
    session_allow_saved_then_remove(DenialKind::Exec, "jq");
}

#[test]
fn session_allow_saved_then_remove_the_session_fs_row_prompts_again() {
    session_allow_saved_then_remove(DenialKind::FsWrite, "/srv/data");
}

#[test]
fn session_allow_saved_then_remove_the_session_net_row_prompts_again() {
    session_allow_saved_then_remove(DenialKind::Net, "example.org");
}

/// A signed `approve.toml` from `toml`, loaded the way a session loads it.
#[cfg(unix)]
pub(super) fn signed_session(
    dir: &Path,
    toml: &str,
) -> (
    PermissionPromptState,
    PathBuf,
    PathBuf,
    agent_mesh_protocol::UserKey,
) {
    let key = agent_mesh_protocol::UserKey::generate();
    let mut file = PolicyFile::parse(toml).unwrap();
    let (signed, refused) = sign_approves(&mut file, |_, _| false, |p| key.sign(p).to_bytes());
    assert!(refused.is_empty() && signed > 0, "{refused:?}");
    let config = dir.join("config.toml");
    std::fs::create_dir(dir.join("ocap")).unwrap();
    std::fs::write(dir.join("ocap/approve.toml"), file.to_toml().unwrap()).unwrap();
    let (policy, warnings) = load_store(&config, Some(key.public().as_bytes()));
    assert!(warnings.is_empty(), "{warnings:?}");
    let mut state = PermissionPromptState {
        ocap_policy: policy,
        ocap_policy_config: Some(config.clone()),
        ..Default::default()
    };
    state.fold_ocap_approvals();
    let key_path = dir.join("identity.pem");
    key.save(&key_path).unwrap();
    (state, config, key_path, key)
}

/// #3684: removing a non-first entry must take THAT entry, in
/// the file and in the session, and leave the others in force.
#[cfg(unix)]
#[test]
fn removing_the_middle_entry_narrows_only_that_entry() {
    let dir = tempfile::tempdir().unwrap();
    let toml = "[[exec]]\ntarget = \"tool-alpha\"\n\n[[exec]]\ntarget = \"tool-bravo\"\n\n[[exec]]\ntarget = \"tool-charlie\"\n";
    let (mut state, config, key, _k) = signed_session(dir.path(), toml);
    let listed = rows(&state, &config);
    remove(&mut state, &config, &row_with(&listed, "tool-bravo"));
    assert_eq!(
        next(&mut state, &config, &key, DenialKind::Exec, "tool-bravo"),
        1
    );
    assert_eq!(
        next(&mut state, &config, &key, DenialKind::Exec, "tool-alpha"),
        0
    );
    assert_eq!(
        next(&mut state, &config, &key, DenialKind::Exec, "tool-charlie"),
        0
    );
    assert_eq!(file_targets(&config), ["tool-alpha", "tool-charlie"]);
}

/// #3684: a read-only and a read-write entry for one path.
/// Removing the rw row withdraws write only; the ro entry still grants read.
/// Removing the ro row afterwards withdraws read.
#[cfg(unix)]
#[test]
fn duplicate_fs_entries_withdraw_only_what_no_remaining_entry_grants() {
    let dir = tempfile::tempdir().unwrap();
    let toml = "[[fs]]\npath = \"/srv/data\"\n\n[[fs]]\npath = \"/srv/data\"\nwrite = true\n";
    let (mut state, config, key, _k) = signed_session(dir.path(), toml);
    let listed = rows(&state, &config);
    assert!(listed
        .iter()
        .all(|r| matches!(r, AuditRow::Durable { active: true, .. })));
    remove(&mut state, &config, &row_with(&listed, "fs rw"));
    assert_eq!(
        next(&mut state, &config, &key, DenialKind::FsWrite, "/srv/data"),
        1
    );
    assert_eq!(
        next(&mut state, &config, &key, DenialKind::FsRead, "/srv/data"),
        0,
        "the surviving read-only entry still grants read"
    );
    // The recalled caveats (what a spawned MCP server inherits) keep read too.
    let base = Caveats {
        fs_read: Scope::only(Vec::<String>::new()),
        fs_write: Scope::only(Vec::<String>::new()),
        ..Caveats::top()
    };
    let recalled = state.recalled_caveats(&base, None).unwrap();
    assert!(recalled.permits_fs_read("/srv/data") && !recalled.permits_fs_write("/srv/data"));
    let after = rows(&state, &config);
    assert!(
        matches!(after[0], AuditRow::Durable { active: true, .. }),
        "{after:?}"
    );
    assert!(!after[0].note(None).contains("unsigned or invalid"));
    remove(&mut state, &config, &after[0]);
    assert_eq!(
        next(&mut state, &config, &key, DenialKind::FsRead, "/srv/data"),
        1
    );
}

/// #3684: an unspent `request_permissions` once-grant for a
/// removed session allow must go with it.
#[test]
fn removing_a_session_allow_also_drops_its_unspent_once_grant() {
    let (_dir, config, key) = fixture();
    let mut state = PermissionPromptState::default();
    let grant = (DenialKind::Exec, "jq".to_string());
    state.session_grants.insert(grant.clone());
    state.pending_once_grants.insert(grant);
    let listed = rows(&state, &config);
    remove(&mut state, &config, &listed[0]);
    assert_eq!(next(&mut state, &config, &key, DenialKind::Exec, "jq"), 1);
}

/// A saved grant (`session-grants.age`) is in `durable_grants` and in
/// `saved_grants`, like a restart or `/permissions save` leaves it.
#[cfg(unix)]
pub(super) fn save(state: &mut PermissionPromptState, kind: DenialKind, target: &str) {
    let grant = (kind, target.to_string());
    state.durable_grants.insert(grant.clone());
    state.saved_grants.insert(grant);
}

/// #3684: a removed target that is also saved says it returns at the next start.
/// #3700: the saved grants have rows, so no line sends the operator to the file.
#[cfg(unix)]
#[test]
fn a_removal_names_the_saved_grant_that_returns_and_the_panel_lists_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut state, config, _key, _k) = signed_session(dir.path(), "[[exec]]\ntarget = \"jq\"\n");
    save(&mut state, DenialKind::Exec, "jq");
    save(&mut state, DenialKind::Net, "saved.example");
    let (listed, _, lines) = ocap_audit::listing(&state);
    assert!(lines.is_empty(), "{lines:?}");
    row_with(&listed, "saved    exec     jq");
    row_with(&listed, "saved    net      saved.example");
    let message = remove(
        &mut state,
        &config,
        &row_with(&listed, "durable  exec     jq"),
    );
    assert!(message.contains("returns at the next start"), "{message}");
}

/// #3684: when a session row is removed but an
/// `approve.toml` entry still covers the target, the result line says so
/// instead of "the next request prompts".
#[cfg(unix)]
#[test]
fn a_removal_names_what_still_covers_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let (mut state, config, key, _k) = signed_session(dir.path(), "[[exec]]\ntarget = \"jq\"\n");
    state.session_grants.insert((DenialKind::Exec, "jq".into()));
    let listed = rows(&state, &config);
    let message = remove(&mut state, &config, &row_with(&listed, "session"));
    assert!(
        message.contains("Still covered by") && !message.contains("The next request prompts"),
        "{message}"
    );
    assert_eq!(next(&mut state, &config, &key, DenialKind::Exec, "jq"), 0);
}

/// #3684: the audit lists the live policy, not just the file.
/// An entry gone from the file mid-session is still in force; it gets a row
/// that says so, and removing it narrows the session without touching the file.
#[cfg(unix)]
#[test]
fn an_entry_missing_from_the_file_is_listed_and_removable_for_this_session() {
    let dir = tempfile::tempdir().unwrap();
    let (mut state, config, key, _k) = signed_session(dir.path(), "[[exec]]\ntarget = \"jq\"\n");
    std::fs::write(dir.path().join("ocap/approve.toml"), "").unwrap();
    let listed = rows(&state, &config);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert!(listed[0]
        .note(None)
        .contains("not in approve.toml any more"));
    let message = remove(&mut state, &config, &listed[0]);
    assert!(message.contains("this session only"), "{message}");
    assert_eq!(next(&mut state, &config, &key, DenialKind::Exec, "jq"), 1);
    let backups = std::fs::read_dir(dir.path().join("ocap")).unwrap().count();
    assert_eq!(backups, 1, "no backup: the file was not rewritten");
}

/// #3684: the audit reads `ocap/approve.toml` beside the config that
/// `ocap_policy_config` names, and reads nothing while it names none. Live
/// `a_reload_beside_a_pinned_config_keeps_the_startup_grants_listed` checks
/// that after a reload the audit reads the file the gate reloaded from.
#[test]
fn the_audit_reads_the_file_the_policy_was_loaded_from() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = PermissionPromptState::default();
    assert_eq!(ocap_audit::read_approve(&state).unwrap(), "");
    std::fs::create_dir(dir.path().join("ocap")).unwrap();
    std::fs::write(dir.path().join("ocap/approve.toml"), "# here\n").unwrap();
    state.ocap_policy_config = Some(dir.path().join("config.toml"));
    assert_eq!(ocap_audit::read_approve(&state).unwrap(), "# here\n");
}

/// #3684: an entry that is not verified is "inactive"; the
/// audit does not claim it was checked for a signature.
#[cfg(unix)]
#[test]
fn an_unverified_entry_reads_inactive() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _config, _key, _k) = signed_session(dir.path(), "[[exec]]\ntarget = \"jq\"\n");
    let text = format!(
        "{}\n[[exec]]\ntarget = \"wc\"\n",
        approve_text(&dir.path().join("config.toml"))
    );
    let listed = ocap_audit::rows(&state, &text).unwrap();
    let note = listed.last().unwrap().note(None);
    assert!(
        note.starts_with("inactive") && !note.contains("unsigned or invalid"),
        "{note}"
    );
}

/// #3684: with a stdio MCP server or a `/flock`
/// member running, every row names it; a net row names the member (the MCP
/// half is its standing text).
#[test]
fn every_row_names_running_children_that_keep_the_authority() {
    for (mcp, flock) in [(true, false), (false, true), (true, true)] {
        let holders = ocap_audit::holders(mcp, flock).unwrap();
        for (row, net) in [
            (
                AuditRow::Session {
                    kind: DenialKind::Exec,
                    target: "jq".into(),
                },
                false,
            ),
            (
                AuditRow::Session {
                    kind: DenialKind::FsWrite,
                    target: "/srv".into(),
                },
                false,
            ),
            (
                AuditRow::Session {
                    kind: DenialKind::Net,
                    target: "h".into(),
                },
                true,
            ),
        ] {
            let note = row.note(Some(&holders));
            let mcp_text = note.contains("stdio MCP server") && note.contains("Reconnect in /mcp");
            assert_eq!(note.contains("/flock member"), flock, "{note}");
            assert_eq!(mcp_text, mcp && !net, "{note}");
            assert!(
                !net || note.contains("MCP servers already connected"),
                "{note}"
            );
            assert!(!note.contains("/mcp reconnect"), "{note}");
            assert!(!row.note(None).contains("/flock"));
        }
    }
    assert!(ocap_audit::holders(false, false).is_none());
}

/// #3684: a malformed `approve.toml` costs its own rows only.
#[test]
fn a_malformed_file_still_lists_the_session_allows() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("ocap")).unwrap();
    std::fs::write(dir.path().join("ocap/approve.toml"), "[[exec\n").unwrap();
    let mut state = PermissionPromptState {
        ocap_policy_config: Some(dir.path().join("config.toml")),
        ..Default::default()
    };
    state.session_grants.insert((DenialKind::Exec, "jq".into()));
    let (rows, _, lines) = ocap_audit::listing(&state);
    assert_eq!(rows.len(), 1);
    assert!(lines.iter().any(|l| l.contains("not valid")), "{lines:?}");
    assert!(ocap_audit::list_lines(&state, None)
        .iter()
        .any(|l| l.contains("jq")));
}

/// #3684: a removal appends a `revoke` record to
/// the permission log, warns that comments are not kept and leaves an
/// owner-only backup.
#[cfg(unix)]
#[test]
fn a_removal_is_journaled_warns_about_comments_and_backs_up_privately() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let (mut state, config, _key, _k) = signed_session(dir.path(), "[[exec]]\ntarget = \"jq\"\n");
    let with_comment = format!("# mine\n{}", approve_text(&config));
    std::fs::write(dir.path().join("ocap/approve.toml"), &with_comment).unwrap();
    let log = dir.path().join("permission-log.jsonl");
    let journal = ocap_audit::Journal {
        path: Some(&log),
        conversation: "c1",
    };
    let row = row_with(&rows(&state, &config), "jq");
    let message = remove_via(&mut state, &with_comment, &row, Some(&journal), None).unwrap();
    assert!(message.contains("comments were not kept"), "{message}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        logged.contains("\"revoke\"") && logged.contains("jq"),
        "{logged}"
    );
    let backup = std::fs::read_dir(dir.path().join("ocap"))
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| e.file_name().to_string_lossy().contains(".backup-"))
        .unwrap();
    assert_eq!(
        backup.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
}

/// #3684: the audit's refusal names its own recovery, not
/// doctor's flag.
#[cfg(unix)]
#[test]
fn a_changed_file_is_refused_in_the_audits_own_words() {
    let dir = tempfile::tempdir().unwrap();
    let (mut state, config, _key, _k) = signed_session(dir.path(), "[[exec]]\ntarget = \"jq\"\n");
    let row = row_with(&rows(&state, &config), "jq");
    let error = remove_via(&mut state, "# stale\n", &row, None, None).unwrap_err();
    assert!(
        error.contains("review it again") && !error.contains("doctor"),
        "{error}"
    );
}
