//! `/ocap audit`, round five (#3684, review r4): a removal test that order
//! cannot fool, a carry that treats spellings as one entry, and result lines
//! that promise nothing the next turn does not.

use super::ocap_audit_gate::{next, remove, row_with, rows};
use super::ocap_audit_live::{key_and_config, signed, start};
use super::ocap_audit_r4::{approve_file, permanent, restarted};
use super::*;
use crate::ocap_audit::AuditRow;
use newt_policy::DenialKind;

/// The file row with this index.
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
