//! `/ocap audit` entry identity (#3684): removal names the entry the row names
//! (by signature, among entries that share its target, across re-signs and
//! rotations), and the result
//! lines and notes say only what is true. Some tests drive the real gate; the
//! others check the listing, the result lines and notes, or `revoke_durable`,
//! directly.

#[cfg(unix)]
use super::ocap_audit_gate::{ask, next, remove_via, request, row_with, save};
use super::ocap_audit_gate::{fixture, open_caveats, remove, remove_running, rows};
#[cfg(unix)]
use super::ocap_audit_live::{key_and_config, signed, signed_state, start};
use super::*;
#[cfg(unix)]
use crate::ocap_audit::AuditRow;
use crate::ocap_audit::{self};
#[cfg(unix)]
use newt_core::ocap_store::load_store;
use newt_core::ocap_store::{CapabilityClass, ExecEntry, FsEntry, NetEntry, Verdict};
use newt_policy::caveats::Scope;
use newt_policy::DenialKind;

#[cfg(unix)]
type Key = agent_mesh_protocol::UserKey;

#[cfg(unix)]
pub(super) fn approve_file(config: &std::path::Path) -> std::path::PathBuf {
    config.with_file_name("ocap").join("approve.toml")
}

/// Swap the root key for a new one, as a rotation does.
#[cfg(unix)]
pub(super) fn rotate(key_path: &std::path::Path) -> Key {
    let k2 = Key::generate();
    std::fs::remove_file(key_path).unwrap();
    k2.save(key_path).unwrap();
    k2
}

#[cfg(unix)]
pub(super) fn permanent(
    state: &mut PermissionPromptState,
    config: &std::path::Path,
    key_path: &std::path::Path,
    target: &str,
) {
    let req = request(DenialKind::Exec, target);
    let (asked, allowed) = ask(state, config, key_path, PromptChoice::AllowPermanent, &req);
    assert!(asked == 1 && allowed);
}

#[cfg(unix)]
pub(super) fn restarted(config: &std::path::Path, key: &Key) -> PermissionPromptState {
    let (policy, _) = load_store(config, Some(key.public().as_bytes()));
    let mut state = PermissionPromptState {
        ocap_policy: policy,
        ..Default::default()
    };
    state.fold_ocap_approvals();
    state
}

/// #3684. Rotate the root key and re-sign the file
/// while the session runs, then answer one "Allow permanently". The reload
/// holds `jq` under the new key; the carry used to add the stale `jq` beside
/// it, and removing that orphan row dropped the live entry. Now `jq` is listed
/// once, active, and removing its row makes `jq` prompt after a reload and at
/// the next start.
#[cfg(unix)]
#[test]
fn a_re_signed_entry_is_listed_once_and_its_row_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let (k1, config, key_path) = key_and_config(dir.path());
    let jq = "[[exec]]\ntarget = \"jq\"\n";
    let (mut state, _) = start(&k1, &config, &signed(&k1, jq));
    let k2 = rotate(&key_path);
    std::fs::write(approve_file(&config), signed(&k2, jq)).unwrap();
    permanent(&mut state, &config, &key_path, "wc");
    let listed = rows(&state, &config);
    let jq_rows: Vec<_> = listed.iter().filter(|r| r.label().contains("jq")).collect();
    assert_eq!(jq_rows.len(), 1, "{listed:?}");
    assert!(matches!(
        jq_rows[0],
        AuditRow::Durable {
            active: true,
            index: Some(_),
            ..
        }
    ));
    remove(&mut state, &config, jq_rows[0]);
    assert_eq!(
        next(&mut state, &config, &key_path, DenialKind::Exec, "jq"),
        1
    );
    permanent(&mut state, &config, &key_path, "tr");
    assert_eq!(
        next(&mut state, &config, &key_path, DenialKind::Exec, "jq"),
        1,
        "after a reload"
    );
    let mut fresh = restarted(&config, &k2);
    assert_eq!(
        next(&mut fresh, &config, &key_path, DenialKind::Exec, "jq"),
        1,
        "at the next start"
    );
}

fn exec(target: &str, sig: &str) -> ExecEntry {
    ExecEntry {
        target: target.into(),
        sig: Some(sig.into()),
        ..Default::default()
    }
}

/// Two in-memory entries per class that share a target and differ only in
/// their signature, `a` first.
fn pair_state() -> PermissionPromptState {
    let mut state = PermissionPromptState::default();
    let file = state.ocap_policy.files.entry(Verdict::Approve).or_default();
    file.exec = vec![exec("jq", "a"), exec("jq", "b")];
    file.fs = ["a", "b"]
        .map(|s| FsEntry {
            path: "/srv/data".into(),
            sig: Some(s.into()),
            ..Default::default()
        })
        .to_vec();
    file.net = ["a", "b"]
        .map(|s| NetEntry {
            host: "h.example".into(),
            sig: Some(s.into()),
            ..Default::default()
        })
        .to_vec();
    state
}

/// #3684: of two entries that share the row's target, removal takes the one
/// with the row's signature, whatever the in-memory order: the second entry
/// and the first, from a fresh state each time, for exec, fs and net alike.
#[test]
fn revoke_durable_removes_only_the_entry_with_the_rows_signature() {
    for (gone, left) in [("b", "a"), ("a", "b")] {
        let mut state = pair_state();
        let gone = Some(gone.to_owned());
        state.revoke_durable(CapabilityClass::Exec, "jq", false, &gone, true);
        state.revoke_durable(CapabilityClass::Fs, "/srv/data", false, &gone, true);
        state.revoke_durable(CapabilityClass::Net, "h.example", false, &gone, true);
        let a = state.ocap_policy.files.get(&Verdict::Approve).unwrap();
        let left = vec![Some(left.to_owned())];
        assert_eq!(
            a.exec.iter().map(|e| e.sig.clone()).collect::<Vec<_>>(),
            left
        );
        assert_eq!(a.fs.iter().map(|e| e.sig.clone()).collect::<Vec<_>>(), left);
        assert_eq!(
            a.net.iter().map(|e| e.sig.clone()).collect::<Vec<_>>(),
            left
        );
    }
}

/// #3684: whether the next request prompts,
/// is refused or runs depends on the gate's mode, which the line cannot see.
#[test]
fn the_line_and_the_row_do_not_promise_a_prompt() {
    let (_dir, config, _key) = fixture();
    let mut state = PermissionPromptState::default();
    state.session_grants.insert((DenialKind::Exec, "jq".into()));
    let row = rows(&state, &config)[0].clone();
    assert!(!row.note(None).contains("prompts"), "{}", row.note(None));
    let message = remove(&mut state, &config, &row);
    assert!(message.ends_with("No longer pre-approved."), "{message}");
}

#[cfg(unix)]
fn fs_state(toml: &str) -> (tempfile::TempDir, PermissionPromptState, std::path::PathBuf) {
    let (dir, state, config, _key) = signed_state(toml);
    (dir, state, config)
}

#[cfg(feature = "rich-tui")]
#[test]
fn access_review_requires_an_explicit_yes_and_keeps_drives_by_default() {
    use newt_policy::HumanQuestionOutcome::{
        Answer, Cancelled, InputClosed, InputFailed, Unavailable,
    };
    for missing in [false, true] {
        for (answer, open) in [
            (Answer("yes".into()), true),
            (Answer("no".into()), false),
            (Answer(String::new()), false),
            (Cancelled, false),
            (InputClosed, false),
            (InputFailed, false),
            (Unavailable, false),
        ] {
            let review = ocap_audit::offer_review(
                &|interaction| {
                    assert_eq!(interaction.default_choice().unwrap().id.as_str(), "no");
                    answer.clone()
                },
                missing,
            );
            assert_eq!(review, open);
        }
    }
}

/// A real signed store grounds the suggestion and the under-lock recheck.
/// A volume that comes back during review must keep its approval.
#[cfg(unix)]
#[test]
fn missing_approval_review_distinguishes_twins_and_rechecks_before_removal() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().canonicalize().unwrap().join("worktree");
    let (_d, mut state, config) = fs_state(&format!(
        "[[fs]]\npath = {target:?}\n\n[[fs]]\npath = {target:?}\nwrite = true\n"
    ));
    let file = approve_file(&config);
    let original = std::fs::read_to_string(&file).unwrap();
    let listed = rows(&state, &config);
    let rw = row_with(&listed, "fs rw");
    let ro = row_with(&listed, "fs ro");
    assert!(rw.note(None).contains("path missing"), "{}", rw.note(None));
    assert!(rw.note(None).contains("Keep"), "{}", rw.note(None));
    assert!(!rw.note(None).contains("removed at once"));
    assert!(rw.missing_write());
    assert!(!ro.missing_write());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    std::fs::create_dir(&target).unwrap();
    assert!(!row_with(&rows(&state, &config), "fs rw").missing_write());
    let err = remove_via(&mut state, &original, &rw, None, None).unwrap_err();
    assert!(err.contains("no longer missing"), "{err}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    assert_eq!(state.live_approvals().len(), 2);
    std::fs::remove_dir(target).unwrap();
    assert_eq!(rows(&state, &config), listed);
    remove(&mut state, &config, &rw);
    assert_eq!(rows(&state, &config), vec![ro]);
}

/// #3684: the clause for the session's own authority
/// is said only when no earlier predicate matched. `/srv/data` ro beside rw:
/// the read is covered by the two durable predicates and by nothing else.
#[cfg(unix)]
#[test]
fn the_session_authority_clause_is_not_added_beside_a_named_coverer() {
    let (_d, mut state, config) =
        fs_state("[[fs]]\npath = \"/srv/data\"\n\n[[fs]]\npath = \"/srv/data\"\nwrite = true\n");
    let rw = row_with(&rows(&state, &config), "fs rw");
    let message = remove(&mut state, &config, &rw);
    assert!(
        message.contains(
            "read is still covered by a durable grant (an approve.toml entry still in force, or one saved with /permissions save) and an approve.toml entry in force."
        ),
        "{message}"
    );
    assert!(!message.contains("session's own authority"), "{message}");
}

/// The clause stays when it is the only coverer: a parent entry.
#[cfg(unix)]
#[test]
fn a_parent_entry_alone_is_named_as_the_sessions_own_authority() {
    let (_d, mut state, config) = fs_state(
        "[[fs]]\npath = \"/srv\"\nwrite = true\n\n[[fs]]\npath = \"/srv/data\"\nwrite = true\n",
    );
    let child = row_with(&rows(&state, &config), "/srv/data");
    let message = remove(&mut state, &config, &child);
    assert!(
        message.contains("Still covered by the session's own authority (a parent entry, or a CLI or config grant)."),
        "{message}"
    );
}

/// #3684: the ceiling narrows what the next turn recalls, so
/// the same removal reads differently with a ceiling than without one.
#[test]
fn a_ceiling_with_a_value_narrows_the_sessions_own_authority() {
    let (_dir, config, _key) = fixture();
    let line = |ceiling: Option<&newt_core::Caveats>| {
        let mut state = PermissionPromptState::default();
        state.session_grants.insert((DenialKind::Exec, "jq".into()));
        state.ocap_policy_config = Some(config.clone());
        let row = rows(&state, &config)[0].clone();
        let base = open_caveats();
        let session = ocap_audit::Session {
            holders: None,
            base: &base,
            ceiling,
            saved: super::ocap_audit_gate::no_store(),
        };
        ocap_audit::remove(&mut state, "", &row, None, &session).unwrap()
    };
    assert!(line(None).contains("Still covered by the session's own authority"));
    let narrow = newt_core::Caveats {
        exec: Scope::only(Vec::<String>::new()),
        ..open_caveats()
    };
    assert!(line(Some(&narrow)).ends_with("No longer pre-approved."));
}

/// #3684: `/flock` has no restart; the way out is `stop`.
#[test]
fn a_flock_member_is_stopped_not_restarted() {
    let (_dir, config, _key) = fixture();
    let mut state = PermissionPromptState::default();
    state.session_grants.insert((DenialKind::Exec, "jq".into()));
    let row = rows(&state, &config)[0].clone();
    for holders in [(false, true), (true, true)] {
        let mut s = PermissionPromptState::default();
        s.session_grants.insert((DenialKind::Exec, "jq".into()));
        let line = remove_running(&mut s, &config, &row, holders);
        assert!(line.contains("/flock stop <name>"), "{line}");
        assert!(!line.contains("restart the member"), "{line}");
    }
    let note = row.note(ocap_audit::holders(false, true).as_ref());
    assert!(
        note.contains("/flock stop <name>") && !note.contains("restart"),
        "{note}"
    );
}

/// #3684: with approve.toml malformed the orphan row
/// says it could not be read; the result line must not say "not in approve.toml".
#[cfg(unix)]
#[test]
fn a_malformed_file_removal_does_not_say_not_in_approve_toml() {
    let dir = tempfile::tempdir().unwrap();
    let (key, config, _key_path) = key_and_config(dir.path());
    let good = signed(&key, "[[exec]]\ntarget = \"jq\"\n");
    let (mut state, _) = start(&key, &config, &good);
    std::fs::write(approve_file(&config), format!("{good}\n[[exec\n")).unwrap();
    let (listed, reviewed, _) = ocap_audit::listing(&state);
    assert!(
        listed[0]
            .note(None)
            .contains("approve.toml could not be read"),
        "{listed:?}"
    );
    let message = remove_via(&mut state, &reviewed, &listed[0], None, None).unwrap();
    assert!(
        message.contains("(approve.toml could not be read)")
            && !message.contains("(not in approve.toml)"),
        "{message}"
    );
}

/// #3684: a rotation without a re-sign. The reload
/// drops `jq` for its signature, the carry keeps it in force, and its row says so.
#[cfg(unix)]
#[test]
fn an_entry_the_reload_dropped_for_its_signature_is_marked_as_kept() {
    let dir = tempfile::tempdir().unwrap();
    let (k1, config, key_path) = key_and_config(dir.path());
    let (mut state, _) = start(&k1, &config, &signed(&k1, "[[exec]]\ntarget = \"jq\"\n"));
    assert!(!row_with(&rows(&state, &config), "jq")
        .note(None)
        .contains("signature"));
    let _k2 = rotate(&key_path);
    permanent(&mut state, &config, &key_path, "wc");
    let listed = rows(&state, &config);
    let note = row_with(&listed, "jq").note(None);
    assert!(
        note.contains("kept from before the last reload, which did not verify it"),
        "{note}"
    );
    assert!(
        !row_with(&listed, "wc").note(None).contains("signature"),
        "the entry the reload verified is plain"
    );
}

/// #3684: a reload of a file that still holds every
/// entry lists each once, with no orphan twin.
#[cfg(unix)]
#[test]
fn a_reload_of_entries_the_file_still_holds_lists_each_once() {
    let dir = tempfile::tempdir().unwrap();
    let (key, config, key_path) = key_and_config(dir.path());
    let text = signed(
        &key,
        "[[exec]]\ntarget = \"jq\"\n\n[[fs]]\npath = \"/srv/data\"\nwrite = true\n\n[[net]]\nhost = \"h.example\"\n",
    );
    let (mut state, _) = start(&key, &config, &text);
    permanent(&mut state, &config, &key_path, "wc");
    let listed = rows(&state, &config);
    assert_eq!(listed.len(), 4, "{listed:?}");
    assert!(
        listed.iter().all(|r| matches!(
            r,
            AuditRow::Durable {
                index: Some(_),
                active: true,
                ..
            }
        )),
        "{listed:?}"
    );
}

/// #3684: a saved grant in a raw spelling
/// answers its own spelling at the gate.
#[cfg(unix)]
#[test]
fn a_saved_grant_in_a_raw_spelling_answers_its_own_spelling() {
    let (_dir, config, key_path) = fixture();
    let mut state = PermissionPromptState::default();
    save(&mut state, DenialKind::FsWrite, "/srv/./data");
    let (asked, allowed) = ask(
        &mut state,
        &config,
        &key_path,
        PromptChoice::Deny,
        &request(DenialKind::FsWrite, "/srv/./data"),
    );
    assert_eq!((asked, allowed), (0, true));
}

/// The plain screen `/ocap audit` prints, before and after one removal, with
/// the removal's result line; the asserts pin its shape.
#[cfg(unix)]
#[test]
fn the_screen_before_and_after_a_removal() {
    let live = tempfile::tempdir().unwrap();
    let target = live.path().canonicalize().unwrap();
    let (_dir, mut state, config, _key) = signed_state(&format!(
        "[[exec]]\ntarget = \"jq\"\n\n[[fs]]\npath = {target:?}\nwrite = true\n"
    ));
    state
        .session_grants
        .insert((DenialKind::Net, "example.org".into()));
    let before = ocap_audit::list_lines(&state, None);
    let row = row_with(&rows(&state, &config), "jq");
    let line = remove(&mut state, &config, &row)
        .replace(&config.parent().unwrap().display().to_string(), "<tmp>");
    let after = ocap_audit::list_lines(&state, None);
    assert_eq!(before.len(), after.len() + 1);
    // The notes the plain listing exists to say.
    assert!(
        before.contains(&format!(
            "durable  fs rw    {}   [removed at once]",
            target.display()
        )),
        "{before:?}"
    );
    assert!(
        before.contains(
            &"session  net      example.org   [MCP servers already connected keep this host until restarted]"
                .to_owned()
        ),
        "{before:?}"
    );
    assert!(line.contains("No longer pre-approved."), "{line}");
    assert!(!after.iter().any(|l| l.contains("jq")));
}
