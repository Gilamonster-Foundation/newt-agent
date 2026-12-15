//! `/ocap audit`, round five (#3684, review r4): a removal test that order
//! cannot fool, a carry that treats spellings as one entry, and result lines
//! that promise nothing the next turn does not.

#[cfg(unix)]
use super::ocap_audit_gate::{next, remove, row_with, rows};
#[cfg(unix)]
use super::ocap_audit_live::{key_and_config, signed, start};
#[cfg(unix)]
use super::ocap_audit_r4::{approve_file, permanent, restarted};
#[cfg(unix)]
use super::*;
#[cfg(unix)]
use crate::ocap_audit::AuditRow;
#[cfg(unix)]
use newt_core::ocap_store::CapabilityClass;
#[cfg(unix)]
use newt_policy::DenialKind;

/// The file row with this index.
#[cfg(unix)]
fn file_row(state: &PermissionPromptState, config: &std::path::Path, i: usize) -> AuditRow {
    rows(state, config)
        .into_iter()
        .find(|r| matches!(r, AuditRow::Durable { index: Some(x), .. } if *x == i))
        .unwrap()
}

/// #3684 (review r4 P3-3, RV1a/RV1b): two VERIFIED fs entries name one path in
/// two spellings. Removing either row first takes that row's entry only, and
/// the other row stays active. Then the other goes, and `/srv/data` prompts
/// now, after a reload and at the next start. The first-row-first order is what
/// a removal that takes the last match gets wrong. Both orders pass at
/// `03bd4d6e0`; the test kills mutant V1.
#[cfg(unix)]
#[test]
fn spelling_twins_leave_the_other_row_active_in_either_order() {
    for first in [0, 1] {
        let dir = tempfile::tempdir().unwrap();
        let (key, config, key_path) = key_and_config(dir.path());
        let text = signed(
            &key,
            "[[fs]]\npath = \"/srv/data/\"\nwrite = true\n\n[[fs]]\npath = \"/srv/data\"\nwrite = true\n",
        );
        let (mut state, warnings) = start(&key, &config, &text);
        assert!(warnings.is_empty(), "{warnings:?}");
        let row = file_row(&state, &config, first);
        let message = remove(&mut state, &config, &row);
        assert!(message.contains("Still covered by"), "{message}");
        let left = rows(&state, &config);
        assert_eq!(left.len(), 1, "order {first}: {left:?}");
        assert!(
            matches!(
                left[0],
                AuditRow::Durable {
                    index: Some(0),
                    active: true,
                    ..
                }
            ),
            "order {first}: the other row must stay active: {left:?}"
        );
        assert_eq!(
            next(
                &mut state,
                &config,
                &key_path,
                DenialKind::FsWrite,
                "/srv/data"
            ),
            0
        );
        let message = remove(&mut state, &config, &left[0]);
        assert!(message.ends_with("No longer pre-approved."), "{message}");
        let prompts = |s: &mut PermissionPromptState| {
            next(s, &config, &key_path, DenialKind::FsWrite, "/srv/data")
        };
        assert_eq!(prompts(&mut state), 1, "order {first}: now");
        permanent(&mut state, &config, &key_path, "tr");
        assert_eq!(prompts(&mut state), 1, "order {first}: after a reload");
        assert_eq!(
            prompts(&mut restarted(&config, &key)),
            1,
            "order {first}: restart"
        );
    }
}

/// #3684 (review r4 P3-2, RV5): a named coverer beside a parent entry. The
/// first line names what covers and promises nothing about removing it; the
/// second, after that entry goes, names the parent. "Until that is removed
/// too" was false there.
#[cfg(unix)]
#[test]
fn a_still_covered_line_ends_after_the_coverers() {
    let dir = tempfile::tempdir().unwrap();
    let (key, config, _key_path) = key_and_config(dir.path());
    let (mut state, _) = start(
        &key,
        &config,
        &signed(
            &key,
            "[[fs]]\npath = \"/srv\"\nwrite = true\n\n[[fs]]\npath = \"/srv/data\"\nwrite = true\n",
        ),
    );
    state
        .session_grants
        .insert((DenialKind::FsWrite, "/srv/data".into()));
    let session = rows(&state, &config)
        .into_iter()
        .find(|r| matches!(r, AuditRow::Session { .. }))
        .unwrap();
    let first = remove(&mut state, &config, &session);
    assert_eq!(
        first,
        format!(
            "Removed session allow: {}. Still covered by a durable grant (an approve.toml entry still in force, or one saved with /permissions save) and an approve.toml entry in force.",
            session.label()
        )
    );
    let child = row_with(&rows(&state, &config), "/srv/data");
    let second = remove(&mut state, &config, &child);
    assert!(
        second.ends_with(
            "Still covered by the session's own authority (a parent entry, or a CLI or config grant)."
        ),
        "{second}"
    );
}

/// #3684 (review r4 P3-5, RV2): the file re-spells a path the session loaded
/// (`/srv/data` to `/srv/./data`, re-signed). A reload then lists one row, the
/// file's, and no orphan "not in approve.toml any more" beside it.
#[cfg(unix)]
#[test]
fn a_reload_after_the_file_re_spells_a_path_lists_no_orphan() {
    let dir = tempfile::tempdir().unwrap();
    let (key, config, key_path) = key_and_config(dir.path());
    let (mut state, _) = start(
        &key,
        &config,
        &signed(&key, "[[fs]]\npath = \"/srv/data\"\nwrite = true\n"),
    );
    std::fs::write(
        approve_file(&config),
        signed(&key, "[[fs]]\npath = \"/srv/./data\"\nwrite = true\n"),
    )
    .unwrap();
    permanent(&mut state, &config, &key_path, "wc");
    let listed = rows(&state, &config);
    assert!(
        !listed
            .iter()
            .any(|r| matches!(r, AuditRow::Durable { index: None, .. })),
        "{listed:?}"
    );
    let fs: Vec<_> = listed
        .iter()
        .filter(|r| r.label().contains("fs rw"))
        .collect();
    assert!(
        matches!(fs[..], [AuditRow::Durable { active: true, .. }]),
        "{listed:?}"
    );
}

/// #3684 (review r5 P2-2, mutant W1: the carry normalizes only the reloaded
/// side). Passes at `43f4ff497`; it kills W1, it did not fail first. A session
/// that loaded a raw fs spelling (`/srv/./data`, blessed
/// as written) reloads an unchanged file. The entry is listed once, active, and
/// not marked as kept from before the reload.
#[cfg(unix)]
#[test]
fn a_reload_of_a_raw_spelled_entry_lists_it_once_unmarked() {
    let dir = tempfile::tempdir().unwrap();
    let (key, config, key_path) = key_and_config(dir.path());
    let (mut state, warnings) = start(
        &key,
        &config,
        &signed(&key, "[[fs]]\npath = \"/srv/./data\"\nwrite = true\n"),
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    permanent(&mut state, &config, &key_path, "wc");
    let listed = rows(&state, &config);
    println!("ROWS after reload: {listed:#?}");
    assert_eq!(listed.len(), 2, "{listed:?}");
    let fs = row_with(&listed, "fs rw");
    assert!(
        matches!(
            fs,
            AuditRow::Durable {
                index: Some(0),
                active: true,
                unverified: false,
                ..
            }
        ),
        "{fs:?}"
    );
    assert!(
        !fs.note(None).contains("kept from before"),
        "{}",
        fs.note(None)
    );
}

/// #3684 (review r5 P2-2, mutant W2: the carry ignores `write`). Passes at
/// `43f4ff497`; it kills W2, it did not fail first. Another writer narrows `/srv/data` rw to ro (re-signed). After a
/// reload the rw entry is still in force here, so it must keep a row: removing
/// every listed row must leave write AND read prompting.
#[cfg(unix)]
#[test]
fn a_reload_after_the_file_drops_write_keeps_the_rw_entry_listed() {
    let dir = tempfile::tempdir().unwrap();
    let (key, config, key_path) = key_and_config(dir.path());
    let (mut state, _) = start(
        &key,
        &config,
        &signed(&key, "[[fs]]\npath = \"/srv/data\"\nwrite = true\n"),
    );
    std::fs::write(
        approve_file(&config),
        signed(&key, "[[fs]]\npath = \"/srv/data\"\n"),
    )
    .unwrap();
    permanent(&mut state, &config, &key_path, "wc");
    let listed = rows(&state, &config);
    println!("ROWS after reload: {listed:#?}");
    assert!(
        listed.iter().any(|r| matches!(
            r,
            AuditRow::Durable {
                class: CapabilityClass::Fs,
                index: None,
                write: true,
                active: true,
                ..
            }
        )),
        "the rw entry in force has no row: {listed:?}"
    );
    // Remove every fs row, re-listing each time.
    for _ in 0..4 {
        let Some(r) = rows(&state, &config)
            .into_iter()
            .find(|r| r.label().contains("/srv/data"))
        else {
            break;
        };
        let line = remove(&mut state, &config, &r);
        println!("REMOVED {}: {line}", r.label());
    }
    assert!(
        !rows(&state, &config)
            .iter()
            .any(|r| r.label().contains("/srv/data")),
        "a row would not go"
    );
    let w = next(
        &mut state,
        &config,
        &key_path,
        DenialKind::FsWrite,
        "/srv/data",
    );
    let rd = next(
        &mut state,
        &config,
        &key_path,
        DenialKind::FsRead,
        "/srv/data",
    );
    assert_eq!(
        (w, rd),
        (1, 1),
        "write/read still in force with no row left"
    );
}
