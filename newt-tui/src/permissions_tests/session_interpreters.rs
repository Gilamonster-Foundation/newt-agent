//! `[tui.permissions] session_interpreters`: an opt-in that lets a prompted
//! `[s]ession allow` hold an interpreter. Empty by default.

use super::danger::{DangerTable, DangerTier};
use super::permission_prompt_tests::{scripted_gate, store_and_conv};
use super::{
    permission_definition, permission_policy, Audience, PermissionPromptState, PromptChoice,
};
use newt_core::interaction_offer::OfferDanger;
use newt_core::{AnswerOutcome, Caveats};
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

fn offered(danger: &DangerTable, audience: Audience) -> (Vec<PromptChoice>, String) {
    let (actions, note) = permission_policy(&python_request(), danger, audience);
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
    let (default, _) = offered(&DangerTable::builtin(), Audience::Terminal);
    assert!(!default.contains(&PromptChoice::AllowSession));

    let opted = DangerTable::builtin().with_session_interpreters(["python3"]);
    assert_eq!(opted.classify(DenialKind::Exec, PYTHON), DangerTier::High);
    let (actions, note) = offered(&opted, Audience::Terminal);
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

/// The opt-in is the terminal's (#3972 review): the web form is exactly the
/// one it had without the opt-in, note included.
#[test]
fn the_web_form_ignores_the_interpreter_opt_in() {
    let opted = DangerTable::builtin().with_session_interpreters(["python3"]);
    let (actions, note) = offered(&opted, Audience::Web);
    assert!(
        !actions.contains(&PromptChoice::AllowSession),
        "{actions:?}"
    );
    assert!(
        note.contains("session authorization is unavailable"),
        "{note}"
    );
    assert_eq!(
        (actions, note),
        offered(&DangerTable::builtin(), Audience::Web)
    );
}

/// A forged web `AllowSession` is refused twice with the opt-in on: by the
/// store, because the published form never offered it, and by the gate, when
/// the stored answer itself was tampered with.
#[test]
fn a_forged_web_session_allow_of_an_opted_in_interpreter_is_refused() {
    let (root, _ws, store, conv) = store_and_conv();
    // A genuine session allow of a low-danger command, to copy into the row.
    let mut low = python_request();
    low.target = "cargo".into();
    let donor_conv = store.create("donor", None).unwrap();
    let donor = store
        .publish_interaction_offer(
            &donor_conv,
            &permission_definition(&low, &DangerTable::builtin(), Audience::Web),
            OfferDanger::Low,
            &[Audience::Web],
        )
        .unwrap();
    let answer = |conv: &str, id: &str| {
        store
            .answer_interaction_offer(conv, id, PromptChoice::AllowSession, Audience::Web)
            .unwrap()
    };
    assert_eq!(answer(&donor_conv, &donor), AnswerOutcome::Answered);

    let mut state = PermissionPromptState {
        web_store: Some(store.clone()),
        ..Default::default()
    };
    let (decision, outcome) = std::thread::scope(|scope| {
        let client = scope.spawn(|| {
            let offer = loop {
                if let Some(offer) = store.pending_interaction_offer(&conv).unwrap() {
                    break offer.instance_id;
                }
                std::thread::yield_now();
            };
            let outcome = answer(&conv, &offer);
            rusqlite::Connection::open(root.path().join("conversations.db"))
                .unwrap()
                .execute(
                    "UPDATE interaction_offers SET outcome = 'answered', response_json =
                       (SELECT response_json FROM interaction_offers WHERE instance_id = ?1)
                     WHERE instance_id = ?2",
                    [&donor, &offer],
                )
                .unwrap();
            outcome
        });
        let mut gate = scripted_gate(
            &mut state,
            base(),
            None,
            None,
            vec![],
            Rc::new(Cell::new(0)),
        );
        gate.conversation_id = conv.clone();
        gate.danger = DangerTable::builtin().with_session_interpreters(["python3"]);
        let decision = gate.ask(&[python_request()]);
        (decision, client.join().unwrap())
    });
    assert_eq!(outcome, AnswerOutcome::InvalidAction);
    assert!(matches!(decision, newt_policy::PermissionDecision::Deny));
    assert!(state.session_grants.is_empty());
    assert_eq!(
        state.decisions.last().unwrap().scope,
        "session-allow-refused-high-danger"
    );
}

/// Recall widens to opted-in interpreters only: a session `Build` grant is
/// still answered by `session_grant_covers`, never replayed as a caveat.
#[test]
fn a_session_build_grant_stays_out_of_recall() {
    let mut state = PermissionPromptState {
        session_interpreters: vec!["python3".to_owned()],
        ..Default::default()
    };
    let python = (DenialKind::Exec, PYTHON.to_owned());
    state.session_grants.insert(python.clone());
    state
        .session_grants
        .insert((DenialKind::Build, "/ws".to_owned()));
    let recalled: Vec<_> = state
        .recalled_grants(&state.danger_table())
        .cloned()
        .collect();
    assert_eq!(recalled, [python]);
}
