//! `/venv use`: an operator-typed interpreter grant for one session.

use super::permission_prompt_tests::scripted_gate;
use super::*;
use newt_policy::caveats::{Caveats, Scope};
use newt_policy::{CaveatsExt as _, DenialKind, PermissionGate as _};
use std::cell::Cell;
use std::rc::Rc;

const PYTHON: &str = "/ws/.venv/bin/python";

fn base() -> Caveats {
    Caveats {
        fs_read: Scope::only(["/ws".into()]),
        fs_write: Scope::only(["/ws".into()]),
        exec: Scope::only(["cargo".into()]),
        ..Caveats::top()
    }
}

fn refreshed(state: &mut PermissionPromptState) -> Caveats {
    let mut gate = scripted_gate(state, base(), None, None, vec![], Rc::new(Cell::new(0)));
    let newt_policy::PermissionDecision::Allow(caveats) = gate.refresh_caveats(&base()) else {
        panic!("refresh must mint");
    };
    caveats
}

/// The operator typed `/venv use .venv`, so the venv's interpreter reaches
/// every dispatch's caveats even though `python` is high-danger: the danger
/// filter guards grants a MODEL'S prompt could talk an operator into, and this
/// one no model asked for.
#[test]
fn an_operator_venv_grant_reaches_the_policy_though_python_is_high_danger() {
    let mut state = PermissionPromptState::default();
    state.set_operator_venv_grants([PYTHON.to_string()]);
    assert!(refreshed(&mut state).permits_exec(PYTHON));

    state.set_operator_venv_grants([]);
    assert!(
        !refreshed(&mut state).permits_exec(PYTHON),
        "`/venv off` takes the grant back"
    );
}

/// Twins: a session grant of the same interpreter (what a prompted
/// `[s]ession allow` would store) is still filtered out, and an operator's
/// standing deny of the interpreter still beats `/venv use`.
#[test]
fn only_the_operator_route_passes_the_danger_filter_and_a_deny_still_wins() {
    let mut state = PermissionPromptState::default();
    state
        .session_grants
        .insert((DenialKind::Exec, PYTHON.to_string()));
    assert!(!refreshed(&mut state).permits_exec(PYTHON));

    let mut state = PermissionPromptState::default();
    state.set_operator_venv_grants([PYTHON.to_string()]);
    state
        .persistent_denials
        .insert((DenialKind::Exec, PYTHON.to_string()));
    assert!(!refreshed(&mut state).permits_exec(PYTHON));
}

/// Rebuilding the session after switching off a venv must preserve an
/// independently approved interpreter and keep a durable one filtered.
#[test]
fn venv_off_keeps_an_independent_session_approval() {
    let other = "/ws/other/bin/python3.13";
    let mut state = PermissionPromptState {
        session_interpreters: vec!["python3".to_owned()],
        ..Default::default()
    };
    state
        .session_grants
        .insert((DenialKind::Exec, other.to_owned()));
    state
        .durable_grants
        .insert((DenialKind::Exec, PYTHON.to_owned()));
    state.set_operator_venv_grants([PYTHON.to_owned()]);
    let active = state.recalled_caveats(&base(), None).unwrap();
    assert!(active.permits_exec(other));
    assert!(active.permits_exec(PYTHON));

    state.set_operator_venv_grants([]);
    let cleared = state.recalled_caveats(&base(), None).unwrap();
    assert!(cleared.permits_exec(other));
    assert!(!cleared.permits_exec(PYTHON));
}

#[test]
fn operator_venv_grants_still_respect_workspace_protection() {
    struct Protected;
    impl PermissionProtection for Protected {
        fn validate_request(&self, _: DenialKind, _: &str) -> anyhow::Result<()> {
            anyhow::bail!("protected by the workspace")
        }
        fn validate_caveats(&self, _: &Caveats) -> anyhow::Result<()> {
            Ok(())
        }
    }
    let mut state = PermissionPromptState {
        protection: Some(std::sync::Arc::new(Protected)),
        ..Default::default()
    };
    state.set_operator_venv_grants([PYTHON.to_string()]);
    assert!(!refreshed(&mut state).permits_exec(PYTHON));
}
