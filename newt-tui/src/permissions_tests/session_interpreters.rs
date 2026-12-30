//! `[tui.permissions] session_interpreters`: an opt-in that lets a prompted
//! `[s]ession allow` hold an interpreter. Empty by default.

use super::danger::{DangerTable, DangerTier};
use super::permission_prompt_tests::scripted_gate;
use super::{permission_policy, Audience, PermissionPromptState, PromptChoice};
use newt_core::Caveats;
use newt_policy::caveats::Scope;
use newt_policy::{CaveatsExt as _, DenialKind, PermissionGate as _, PermissionRequest};
use std::cell::Cell;
use std::rc::Rc;

const PYTHON: &str = "/ws/.venv/bin/python3.13";

fn python_request() -> PermissionRequest {
    PermissionRequest {
        tool: "run_command".into(),
        kind: DenialKind::Exec,
        target: PYTHON.into(),
        reason: "run the test script".into(),
        harness_bound: false,
    }
}

fn offered(danger: &DangerTable) -> (Vec<PromptChoice>, String) {
    let (actions, note) = permission_policy(&python_request(), danger, Audience::Terminal);
    (
        actions.into_iter().map(|a| a.action).collect(),
        note.unwrap_or_default(),
    )
}

/// Default: no session allow for an interpreter. Opted in: session allow is
/// offered, a permanent allow is not, and the note says why the session
/// allow is there.
#[test]
fn the_prompt_offers_session_allow_only_for_an_opted_in_interpreter() {
    let (default, _) = offered(&DangerTable::builtin());
    assert!(!default.contains(&PromptChoice::AllowSession));

    let opted = DangerTable::builtin().with_session_interpreters(["python3"]);
    assert_eq!(opted.classify(DenialKind::Exec, PYTHON), DangerTier::High);
    let (actions, note) = offered(&opted);
    assert!(actions.contains(&PromptChoice::AllowSession), "{actions:?}");
    assert!(
        !actions.contains(&PromptChoice::AllowPermanent),
        "{actions:?}"
    );
    assert!(note.contains("session_interpreters"), "{note}");
}

fn base() -> Caveats {
    Caveats {
        exec: Scope::only(["cargo".into()]),
        ..Caveats::top()
    }
}

#[test]
fn the_interpreter_opt_in_follows_the_session_when_rebuilding_caveats() {
    let mut first = PermissionPromptState {
        session_interpreters: vec!["python3".to_owned()],
        ..Default::default()
    };
    let mut second = PermissionPromptState::default();
    for state in [&mut first, &mut second] {
        state
            .session_grants
            .insert((DenialKind::Exec, PYTHON.to_owned()));
    }
    for (state, expected) in [(&first, true), (&second, false), (&first, true)] {
        let recalled = state.recalled_caveats(&base(), None).unwrap();
        assert_eq!(recalled.permits_exec(PYTHON), expected);
        assert!(!recalled.permits_exec("/other/python3.13"));
    }
}

#[test]
fn the_interpreter_opt_in_never_recalls_a_permanent_grant() {
    let mut state = PermissionPromptState {
        session_interpreters: vec!["python3".to_owned()],
        ..Default::default()
    };
    state
        .durable_grants
        .insert((DenialKind::Exec, PYTHON.to_owned()));
    assert!(!state
        .recalled_caveats(&base(), None)
        .unwrap()
        .permits_exec(PYTHON));
}

/// The answer is enforced and recalled by the same rule the form uses: with
/// the opt-in a session allow of python sticks for later dispatches; without
/// it the answer is refused even if a client sends it.
#[test]
fn a_session_allow_of_an_opted_in_interpreter_is_held_and_recalled() {
    for (danger, held) in [
        (DangerTable::builtin(), false),
        (
            DangerTable::builtin().with_session_interpreters(["python3"]),
            true,
        ),
    ] {
        let mut state = PermissionPromptState::default();
        let mut gate = scripted_gate(
            &mut state,
            base(),
            None,
            None,
            vec![PromptChoice::AllowSession],
            Rc::new(Cell::new(0)),
        );
        gate.danger = danger;
        let answered = matches!(
            gate.ask(&[python_request()]),
            newt_policy::PermissionDecision::Allow(_)
        );
        assert_eq!(answered, held);
        let newt_policy::PermissionDecision::Allow(refreshed) = gate.refresh_caveats(&base())
        else {
            panic!("refresh must mint");
        };
        assert_eq!(refreshed.permits_exec(PYTHON), held);
    }
}
