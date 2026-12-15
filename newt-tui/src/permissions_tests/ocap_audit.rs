//! `/ocap audit` end to end at the state level.

use super::*;
use crate::ocap_audit::{self, AuditRow};
use newt_core::ocap_store::{load_store, sign_approves, CapabilityClass, PolicyFile};
#[cfg(unix)]
use newt_policy::caveats::{Caveats, CaveatsExt as _, Scope};
use newt_policy::DenialKind;

#[cfg(unix)]
fn remove(state: &mut PermissionPromptState, text: &str, row: &AuditRow) -> Result<String, String> {
    super::ocap_audit_gate::remove_via(state, text, row, None, None)
}

#[cfg(unix)]
fn base() -> Caveats {
    Caveats {
        exec: Scope::only(Vec::<String>::new()),
        ..Caveats::top()
    }
}

/// Everything that lets `cmd` run without a prompt: the session allows, the
/// recalled durable grants, the prompt-time pre-answer and the minted caveats.
#[cfg(unix)]
fn covered(state: &PermissionPromptState, cmd: &str) -> bool {
    let req = newt_policy::PermissionRequest {
        tool: "run_command".into(),
        kind: DenialKind::Exec,
        target: cmd.into(),
        reason: String::new(),
        harness_bound: false,
    };
    session_grant_covers(&state.session_grants, &req)
        || state
            .durable_grants
            .contains(&(DenialKind::Exec, cmd.into()))
        || newt_core::ocap_store::evaluate_request(&state.ocap_policy, DenialKind::Exec, cmd)
            == Some(newt_core::ocap_store::Verdict::Approve)
        || state
            .recalled_caveats(&base(), None)
            .unwrap()
            .permits_exec(cmd)
}

/// A signed `approve.toml` in a temp dir, loaded the way a session loads it.
fn session_with_store(
    dir: &std::path::Path,
    targets: &[&str],
) -> (
    PermissionPromptState,
    std::path::PathBuf,
    String,
    agent_mesh_protocol::UserKey,
) {
    let key = agent_mesh_protocol::UserKey::generate();
    let toml: String = targets
        .iter()
        .map(|t| format!("[[exec]]\ntarget = {t:?}\n\n"))
        .collect();
    let mut file = PolicyFile::parse(&toml).unwrap();
    let (signed, _) = sign_approves(&mut file, |_, _| false, |p| key.sign(p).to_bytes());
    assert_eq!(signed, targets.len());
    let config = dir.join("config.toml");
    std::fs::create_dir(dir.join("ocap")).unwrap();
    let text = file.to_toml().unwrap();
    std::fs::write(dir.join("ocap/approve.toml"), &text).unwrap();
    let (policy, warnings) = load_store(&config, Some(key.public().as_bytes()));
    assert!(warnings.is_empty(), "{warnings:?}");
    let mut state = PermissionPromptState {
        ocap_policy: policy,
        ocap_policy_config: Some(config.clone()),
        ..Default::default()
    };
    assert_eq!(state.fold_ocap_approvals(), targets.len());
    (state, config, text, key)
}

/// #3684: the operator answered "Session allow" or "Allow permanently" to a
/// command by mistake and had no way to take it back; the approval kept
/// covering requests until restart (and forever, for the durable one). After
/// removal through the audit action the next covered request must need a
/// prompt again IN THE SAME SESSION, the rewritten file must still verify the
/// other entry's signature, and a backup holding the old bytes must exist.
#[cfg(unix)]
#[test]
fn removing_a_mistaken_approval_makes_the_next_request_prompt_again() {
    let temp = tempfile::tempdir().unwrap();
    let (mut state, config, text, key) = session_with_store(temp.path(), &["rm", "cargo"]);
    state
        .session_grants
        .insert((DenialKind::Exec, "curl".into()));
    assert!(covered(&state, "curl") && covered(&state, "rm") && covered(&state, "cargo"));

    let rows = ocap_audit::rows(&state, &text).unwrap();
    let pick = |label: &str| {
        rows.iter()
            .find(|r| r.label().ends_with(label))
            .unwrap()
            .clone()
    };
    let msg = remove(&mut state, &text, &pick(" curl")).unwrap();
    assert!(msg.contains("curl"), "{msg}");
    assert!(!covered(&state, "curl"), "session allow still covers");

    remove(&mut state, &text, &pick(" rm")).unwrap();
    assert!(!covered(&state, "rm"), "durable approval still covers");
    assert!(
        covered(&state, "cargo"),
        "an unrelated approval was narrowed"
    );

    // The file: only `cargo` is left, and it still verifies; the old bytes are kept.
    let dir = temp.path().join("ocap");
    let left = std::fs::read_to_string(dir.join("approve.toml")).unwrap();
    let file = PolicyFile::parse(&left).unwrap();
    assert_eq!(file.exec.len(), 1);
    assert_eq!(file.exec[0].target, "cargo");
    let backups: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .contains("approve.toml.backup-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(std::fs::read_to_string(backups[0].path()).unwrap(), text);
    // Reloading is the proof the survivor's signature was untouched: it
    // verifies against the key, with no warning, and still grants.
    let (reloaded, warnings) = load_store(&config, Some(key.public().as_bytes()));
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(
        newt_core::ocap_store::approved_grants(&reloaded),
        [(DenialKind::Exec, "cargo".to_string())]
    );
}

#[test]
fn rows_list_session_allows_then_durable_entries_with_a_live_note() {
    let temp = tempfile::tempdir().unwrap();
    let (mut state, _config, text, _key) = session_with_store(temp.path(), &["cargo"]);
    state
        .session_grants
        .insert((DenialKind::Net, "example.org".into()));
    let rows = ocap_audit::rows(&state, &text).unwrap();
    assert!(matches!(rows[0], AuditRow::Session { .. }));
    assert!(matches!(
        rows[1],
        AuditRow::Durable {
            class: CapabilityClass::Exec,
            active: true,
            ..
        }
    ));
    assert!(rows[0].note(None).contains("MCP servers already connected"));
    assert!(rows[1].note(None).contains("removed at once") || cfg!(windows));
    assert!(!rows[1].note(None).contains("prompts"));
}
