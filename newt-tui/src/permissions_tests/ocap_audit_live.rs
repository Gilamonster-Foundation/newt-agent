//! `/ocap audit` after a reload, beside twins and overlaps (#3684).
//! Most tests drive the real gate and judge what is in force by the prompts the
//! next request raises. The rest check the listing, the result line or the
//! saved set directly.

#[cfg(unix)]
use super::ocap_audit_gate::{ask, durable_row, next, remove, request, row_with, save};
use super::ocap_audit_gate::{fixture, remove_running, remove_via, rows};
use super::workflow::review_session_grants;
#[cfg(unix)]
use super::workflow::{load_session_grants, store_session_grants};
use super::*;
use crate::ocap_audit::{self, AuditRow};
#[cfg(unix)]
use newt_core::ocap_store::{load_store, sign_approves, PolicyFile};
use newt_policy::DenialKind;
#[cfg(unix)]
use std::path::{Path, PathBuf};

#[cfg(unix)]
type Key = agent_mesh_protocol::UserKey;

/// `(key, config.toml, identity.pem)` in `dir`, with an empty `ocap/` beside it.
#[cfg(unix)]
pub(super) fn key_and_config(dir: &Path) -> (Key, PathBuf, PathBuf) {
    let key = Key::generate();
    let key_path = dir.join("identity.pem");
    key.save(&key_path).unwrap();
    std::fs::create_dir_all(dir.join("ocap")).unwrap();
    (key, dir.join("config.toml"), key_path)
}

#[cfg(unix)]
pub(super) fn signed(key: &Key, toml: &str) -> String {
    let mut file = PolicyFile::parse(toml).unwrap();
    let (n, refused) = sign_approves(&mut file, |_, _| false, |p| key.sign(p).to_bytes());
    assert!(refused.is_empty() && n > 0, "{refused:?}");
    file.to_toml().unwrap()
}

/// A session started over `text`, loaded the way chat start-up loads it.
#[cfg(unix)]
pub(super) fn start(key: &Key, config: &Path, text: &str) -> (PermissionPromptState, Vec<String>) {
    std::fs::write(config.with_file_name("ocap").join("approve.toml"), text).unwrap();
    let (policy, warnings) = load_store(config, Some(key.public().as_bytes()));
    let mut state = PermissionPromptState {
        ocap_policy: policy,
        ocap_policy_config: Some(config.to_path_buf()),
        ..Default::default()
    };
    state.fold_ocap_approvals();
    (state, warnings)
}

#[cfg(unix)]
fn durable_indexes(rows: &[AuditRow], active: bool) -> Vec<Option<usize>> {
    rows.iter()
        .filter_map(|r| match r {
            AuditRow::Durable {
                index, active: a, ..
            } if *a == active => Some(*index),
            _ => None,
        })
        .collect()
}

/// Remove the row marked active, then check the entry cannot come back: not in
/// this session, not at the next start, not after an unrelated "Allow
/// permanently" (which reloads the file).
#[cfg(unix)]
fn removed_entry_stays_removed(
    key: &Key,
    config: &Path,
    key_path: &Path,
    mut state: PermissionPromptState,
) {
    let listed = rows(&state, config);
    let picked = listed
        .iter()
        .find(|r| matches!(r, AuditRow::Durable { active: true, .. }))
        .unwrap_or_else(|| panic!("no active row in {listed:?}"))
        .clone();
    remove(&mut state, config, &picked);
    let jq = |s: &mut PermissionPromptState| next(s, config, key_path, DenialKind::Exec, "jq");
    assert_eq!(jq(&mut state), 1, "same session: the removed entry grants");
    let (policy, _) = load_store(config, Some(key.public().as_bytes()));
    let mut restarted = PermissionPromptState {
        ocap_policy: policy,
        ..Default::default()
    };
    restarted.fold_ocap_approvals();
    assert_eq!(
        jq(&mut restarted),
        1,
        "next start: the removed entry grants"
    );
    let other = request(DenialKind::Exec, "wc");
    let (asked, allowed) = ask(
        &mut state,
        config,
        key_path,
        PromptChoice::AllowPermanent,
        &other,
    );
    assert!(asked == 1 && allowed);
    assert_eq!(
        jq(&mut state),
        1,
        "after a reload: the removed entry grants"
    );
}

/// #3684: an unsigned entry ahead of its signed twin took the
/// "active" mark, so removing "the active row" left the signed entry in the
/// file to grant again at the next start and after any reload.
#[cfg(unix)]
#[test]
fn an_unsigned_twin_ahead_of_the_signed_entry_does_not_take_the_active_mark() {
    let dir = tempfile::tempdir().unwrap();
    let (key, config, key_path) = key_and_config(dir.path());
    let one = "[[exec]]\ntarget = \"jq\"\n";
    let text = format!("{one}\n{}", signed(&key, one));
    let (state, warnings) = start(&key, &config, &text);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let listed = rows(&state, &config);
    assert_eq!(durable_indexes(&listed, true), [Some(1)], "{listed:?}");
    assert_eq!(durable_indexes(&listed, false), [Some(0)], "{listed:?}");
    removed_entry_stays_removed(&key, &config, &key_path, state);
}

/// #3684: the same, with a twin signed by another key (a
/// rotation) ahead of the entry this session verified.
#[cfg(unix)]
#[test]
fn a_stale_key_twin_ahead_of_the_signed_entry_does_not_take_the_active_mark() {
    let dir = tempfile::tempdir().unwrap();
    let (key, config, key_path) = key_and_config(dir.path());
    let one = "[[exec]]\ntarget = \"jq\"\n";
    let text = format!("{}\n{}", signed(&Key::generate(), one), signed(&key, one));
    let (state, warnings) = start(&key, &config, &text);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let listed = rows(&state, &config);
    assert_eq!(durable_indexes(&listed, true), [Some(1)], "{listed:?}");
    removed_entry_stays_removed(&key, &config, &key_path, state);
}

/// #3684: another writer removes `jq` from the file, then this
/// session answers "Allow permanently" to something else. The gate reloads the
/// policy; `jq` stays in force, so it must stay listed and removable.
#[cfg(unix)]
#[test]
fn a_reload_after_another_writer_removed_an_entry_keeps_it_listed() {
    let dir = tempfile::tempdir().unwrap();
    let (key, config, key_path) = key_and_config(dir.path());
    let (mut state, _) = start(&key, &config, &signed(&key, "[[exec]]\ntarget = \"jq\"\n"));
    std::fs::write(config.with_file_name("ocap").join("approve.toml"), "").unwrap();
    let other = request(DenialKind::Exec, "wc");
    let (asked, allowed) = ask(
        &mut state,
        &config,
        &key_path,
        PromptChoice::AllowPermanent,
        &other,
    );
    assert!(asked == 1 && allowed);
    let (listed, _, lines) = ocap_audit::listing(&state);
    assert!(
        listed.iter().any(|r| r.label().contains("jq")),
        "jq is in force with no row: {listed:?} {lines:?}"
    );
    let message = remove(&mut state, &config, &row_with(&listed, "jq"));
    assert!(message.contains("this session only"), "{message}");
    assert_eq!(
        next(&mut state, &config, &key_path, DenialKind::Exec, "jq"),
        1
    );
}

/// #3684: `$NEWT_CONFIG` names another config, so the gate
/// reloads beside it. The start-up grants stay in force and must stay listed,
/// and the audit must read the file the gate reloaded from.
#[cfg(unix)]
#[test]
fn a_reload_beside_a_pinned_config_keeps_the_startup_grants_listed() {
    let dir = tempfile::tempdir().unwrap();
    let (key, user_config, key_path) = key_and_config(dir.path());
    let (mut state, _) = start(
        &key,
        &user_config,
        &signed(&key, "[[exec]]\ntarget = \"jq\"\n"),
    );
    std::fs::create_dir_all(dir.path().join("pinned/ocap")).unwrap();
    let pinned = dir.path().join("pinned/config.toml");
    let other = request(DenialKind::Exec, "wc");
    let (asked, allowed) = ask(
        &mut state,
        &pinned,
        &key_path,
        PromptChoice::AllowPermanent,
        &other,
    );
    assert!(asked == 1 && allowed);
    let (listed, _, lines) = ocap_audit::listing(&state);
    assert!(
        listed.iter().any(|r| r.label().contains("jq")),
        "jq is in force with no row: {listed:?} {lines:?}"
    );
    let jq = row_with(&listed, "jq");
    assert!(
        matches!(jq, AuditRow::Durable { index: None, .. }),
        "the audit must read the file the gate reloaded from: {jq:?}"
    );
    let wc = row_with(&listed, "wc");
    assert!(
        matches!(
            wc,
            AuditRow::Durable {
                index: Some(0),
                active: true,
                ..
            }
        ),
        "the audit must read the file the gate reloaded from: {wc:?}"
    );
    remove(&mut state, &pinned, &jq);
    assert_eq!(
        next(&mut state, &pinned, &key_path, DenialKind::Exec, "jq"),
        1
    );
}

#[cfg(unix)]
pub(super) fn signed_state(
    toml: &str,
) -> (tempfile::TempDir, PermissionPromptState, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let (key, config, key_path) = key_and_config(dir.path());
    let (state, warnings) = start(&key, &config, &signed(&key, toml));
    assert!(warnings.is_empty(), "{warnings:?}");
    (dir, state, config, key_path)
}

/// #3684: `/srv` rw stays beside `/srv/data` rw. The next
/// turn permits `/srv/data` by prefix, so the result line must not say the
/// next request prompts.
#[cfg(unix)]
#[test]
fn an_overlapping_parent_entry_still_covers_the_removed_child() {
    let (_dir, mut state, config, _key) = signed_state(
        "[[fs]]\npath = \"/srv\"\nwrite = true\n\n[[fs]]\npath = \"/srv/data\"\nwrite = true\n",
    );
    let child = row_with(&rows(&state, &config), "/srv/data");
    let message = remove(&mut state, &config, &child);
    assert!(
        message.contains("Still covered by") && !message.contains("No longer pre-approved"),
        "{message}"
    );
}

/// #3684: `/srv/data` ro and rw. Removing the rw row withdraws
/// write only, and the line must say which kind still runs.
#[cfg(unix)]
#[test]
fn removing_write_beside_read_names_the_kind_that_is_still_covered() {
    let (_dir, mut state, config, key) = signed_state(
        "[[fs]]\npath = \"/srv/data\"\n\n[[fs]]\npath = \"/srv/data\"\nwrite = true\n",
    );
    let rw = row_with(&rows(&state, &config), "fs rw");
    let message = remove(&mut state, &config, &rw);
    assert_eq!(
        next(&mut state, &config, &key, DenialKind::FsWrite, "/srv/data"),
        1
    );
    assert_eq!(
        next(&mut state, &config, &key, DenialKind::FsRead, "/srv/data"),
        0
    );
    assert!(
        message.contains("write is no longer pre-approved")
            && message.contains("read is still covered by")
            && !message.contains("will not prompt"),
        "{message}"
    );
}

/// #3684: with a stdio MCP server and a `/flock` member
/// running, the result line (the record of what was done) names both.
#[test]
fn the_result_line_names_running_children() {
    let (_dir, config, _key) = fixture();
    let mut state = PermissionPromptState::default();
    state.session_grants.insert((DenialKind::Exec, "jq".into()));
    let row = rows(&state, &config)[0].clone();
    let message = remove_running(&mut state, &config, &row, (true, true));
    assert!(
        message.contains("stdio MCP server")
            && message.contains("/flock member")
            && message.contains("Reconnect in /mcp")
            && !message.contains("/mcp reconnect"),
        "{message}"
    );
}

/// #3684: a `/flock` member holds the session's net authority
/// too; the row and the result line name it, and name the MCP servers always.
#[test]
fn a_net_row_and_its_result_line_name_a_running_flock_member() {
    let holders = ocap_audit::holders(false, true).unwrap();
    let row = AuditRow::Session {
        kind: DenialKind::Net,
        target: "example.org".into(),
    };
    assert!(row.note(Some(&holders)).contains("/flock member"));
    assert!(!row.note(None).contains("/flock"));
    for note in [row.note(Some(&holders)), row.note(None)] {
        assert!(note.contains("MCP servers already connected"), "{note}");
    }
    let (_dir, config, _key) = fixture();
    let mut state = PermissionPromptState::default();
    state
        .session_grants
        .insert((DenialKind::Net, "example.org".into()));
    let message = remove_running(&mut state, &config, &row, (false, true));
    assert!(
        message.contains("/flock member") && message.contains("MCP servers already connected"),
        "{message}"
    );
    state
        .session_grants
        .insert((DenialKind::Net, "example.org".into()));
    let message = remove_running(&mut state, &config, &row, (false, false));
    assert!(
        message.contains("MCP servers already connected"),
        "{message}"
    );
}

/// #3684: "Allow permanently" on a path the writer normalizes
/// (`/srv/data/` is stored as `/srv/data`) prompted again for the same request
/// in the same turn.
#[cfg(unix)]
#[test]
fn allow_permanently_a_non_normalized_fs_path_then_the_same_request_runs() {
    let (_dir, config, key) = fixture();
    let mut state = PermissionPromptState::default();
    for target in ["/srv/data/", "/srv/./other", "/srv/plain"] {
        let req = request(DenialKind::FsWrite, target);
        let (asked, allowed) = ask(
            &mut state,
            &config,
            &key,
            PromptChoice::AllowPermanent,
            &req,
        );
        assert!(asked == 1 && allowed);
        let again = next(&mut state, &config, &key, DenialKind::FsWrite, target);
        assert_eq!(again, 0, "{target}: the same request prompts again");
    }
}

/// #3684: each durable pre-answer matches the normalized
/// spelling on its own. A verified entry in the policy answers `/srv/data/`
/// with no recalled grant, and a recalled grant answers it with no entry.
#[cfg(unix)]
#[test]
fn each_durable_pre_answer_matches_the_normalized_fs_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let (key, config, key_path) = key_and_config(dir.path());
    let text = signed(&key, "[[fs]]\npath = \"/srv/data\"\nwrite = true\n");
    std::fs::write(config.with_file_name("ocap").join("approve.toml"), text).unwrap();
    let (policy, _) = load_store(&config, Some(key.public().as_bytes()));
    let mut entry_only = PermissionPromptState {
        ocap_policy: policy,
        ..Default::default()
    };
    let spelled = request(DenialKind::FsWrite, "/srv/data/");
    let (asked, allowed) = ask(
        &mut entry_only,
        &config,
        &key_path,
        PromptChoice::Deny,
        &spelled,
    );
    assert_eq!((asked, allowed), (0, true), "the policy entry alone");
    let mut grant_only = PermissionPromptState::default();
    grant_only
        .durable_grants
        .insert((DenialKind::FsWrite, "/srv/data".into()));
    let (asked, allowed) = ask(
        &mut grant_only,
        &config,
        &key_path,
        PromptChoice::Deny,
        &spelled,
    );
    assert_eq!((asked, allowed), (0, true), "the recalled grant alone");
}

/// The permanent case's live effect, without the row count: remove the durable
/// row and ask again.
#[cfg(unix)]
fn permanent_live_effect(kind: DenialKind, target: &str) {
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
    let listed = rows(&state, &config);
    remove(&mut state, &config, &durable_row(&listed));
    assert_eq!(next(&mut state, &config, &key, kind, target), 1);
}

#[cfg(unix)]
#[test]
fn permanent_live_effect_exec() {
    permanent_live_effect(DenialKind::Exec, "jq");
}

#[cfg(unix)]
#[test]
fn permanent_live_effect_fs_rw() {
    permanent_live_effect(DenialKind::FsWrite, "/srv/data");
}

#[cfg(unix)]
#[test]
fn permanent_live_effect_net() {
    permanent_live_effect(DenialKind::Net, "example.org");
}

/// #3684: a file that does not parse still holds its entries;
/// the live ones are not "gone from approve.toml".
#[cfg(unix)]
#[test]
fn a_malformed_file_does_not_say_the_live_entries_left_it() {
    let dir = tempfile::tempdir().unwrap();
    let (key, config, _key_path) = key_and_config(dir.path());
    let good = signed(&key, "[[exec]]\ntarget = \"jq\"\n");
    let (state, _) = start(&key, &config, &good);
    std::fs::write(
        config.with_file_name("ocap").join("approve.toml"),
        format!("{good}\n[[exec\n"),
    )
    .unwrap();
    let (listed, _, _) = ocap_audit::listing(&state);
    let note = listed[0].note(None);
    assert!(
        note.contains("could not be read") && !note.contains("not in approve.toml any more"),
        "{note}"
    );
}

/// #3684: a save adds this session's snapshot to
/// the recalled grants and nothing else from the store.
#[test]
fn a_save_adds_only_this_sessions_snapshot() {
    let mut state = PermissionPromptState::default();
    state.session_grants.insert((DenialKind::Exec, "wc".into()));
    let yes = |_: &SurfaceInteraction| HumanQuestionOutcome::Answer("yes".into());
    let store: newt_core::durable_grants::GrantSet = [
        (DenialKind::Exec, "other-session".to_string()),
        (DenialKind::Exec, "wc".to_string()),
    ]
    .into_iter()
    .collect();
    review_session_grants(&mut state, None, None, &yes, |_| Ok(store.clone())).unwrap();
    assert!(state
        .durable_grants
        .contains(&(DenialKind::Exec, "wc".into())));
    assert!(!state
        .durable_grants
        .contains(&(DenialKind::Exec, "other-session".into())));
}

/// #3684: a saved fs grant spelled `/srv/./data`
/// is withdrawn by the `/srv/data` row, and the line says it returns.
#[cfg(unix)]
#[test]
fn a_saved_fs_grant_in_another_spelling_is_withdrawn_and_named() {
    let (_dir, mut state, config, _key) =
        signed_state("[[fs]]\npath = \"/srv/data\"\nwrite = true\n");
    save(&mut state, DenialKind::FsWrite, "/srv/./data");
    let row = durable_row(&rows(&state, &config));
    let message = remove(&mut state, &config, &row);
    assert!(message.contains("returns at the next start"), "{message}");
    assert!(!state
        .durable_grants
        .contains(&(DenialKind::FsWrite, "/srv/./data".into())));
}

/// #3700: two saved grants, one removed through the audit, then a restart.
/// Only the other returns. Undoing one save used to mean deleting the store,
/// which dropped every workspace's saved grants. Real store and real keys.
#[cfg(unix)]
#[test]
fn a_saved_grant_removed_in_the_audit_does_not_return_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let (_k, config, key_path) = key_and_config(dir.path());
    let _lock = newt_core::process_env::lock();
    let was = std::env::var("NEWT_CONFIG_DIR").ok();
    newt_core::process_env::set_var("NEWT_CONFIG_DIR", dir.path().to_str().unwrap());

    let grant = |target: &str| (DenialKind::Exec, target.to_string());
    let both = newt_core::durable_grants::GrantSet::from([grant("jq"), grant("wc")]);
    let (config, key) = (Some(config.as_path()), Some(key_path.as_path()));
    store_session_grants(config, key, dir.path(), &both).unwrap();
    let restart = || {
        let saved = load_session_grants(config, key, dir.path()).unwrap();
        PermissionPromptState {
            saved_grants: saved.clone(),
            durable_grants: saved,
            ..Default::default()
        }
    };
    let mut state = restart();
    let (listed, _, _) = ocap_audit::listing(&state);
    assert_eq!(listed.len(), 2, "{listed:?}");
    let row = row_with(&listed, "saved    exec     jq");
    let base = newt_core::Caveats {
        exec: newt_policy::caveats::Scope::only(Vec::<String>::new()),
        ..newt_core::Caveats::top()
    };
    let mut session = ocap_audit::Session {
        holders: None,
        base: &base,
        ceiling: None,
        saved: super::ocap_audit_gate::no_store(),
    };
    // A store that cannot be written leaves the session as it was.
    assert!(ocap_audit::remove(&mut state, "", &row, None, &session).is_err());
    assert!(state.durable_grants.contains(&grant("jq")));

    session.saved = ocap_audit::SavedStore {
        config,
        key,
        workspace: dir.path(),
    };
    let message = ocap_audit::remove(&mut state, "", &row, None, &session).unwrap();
    assert!(message.ends_with("No longer pre-approved."), "{message}");
    let left = newt_core::durable_grants::GrantSet::from([grant("wc")]);
    assert_eq!(state.durable_grants, left);
    assert_eq!(state.saved_grants, left);
    assert_eq!(restart().durable_grants, left);

    match was {
        Some(was) => newt_core::process_env::set_var("NEWT_CONFIG_DIR", &was),
        None => newt_core::process_env::remove_var("NEWT_CONFIG_DIR"),
    }
}

/// #3684: a failed journal write is on the result line.
#[test]
fn a_failed_journal_write_is_on_the_result_line() {
    let (dir, config, _key) = fixture();
    let blocker = dir.path().join("not-a-dir");
    std::fs::write(&blocker, "x").unwrap();
    let log = blocker.join("permission-log.jsonl");
    let journal = ocap_audit::Journal {
        path: Some(&log),
        conversation: "c1",
    };
    let mut state = PermissionPromptState::default();
    state.session_grants.insert((DenialKind::Exec, "jq".into()));
    let row = rows(&state, &config)[0].clone();
    let message = remove_via(&mut state, "", &row, Some(&journal), None).unwrap();
    assert!(message.contains("permission log"), "{message}");
}
