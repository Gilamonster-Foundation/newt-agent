use super::*;

fn one_decision_intake() -> newt_core::agentic::PromptIntake {
    let intake = newt_core::agentic::PromptIntake::analyze(
        "Mark-then-rotate should be ordered so the drain sees the conversation \
         the action belonged to (drain before rotation, or stamp actions with \
         the conversation id).",
    );
    assert_eq!(
        intake.manifest().decisions().len(),
        1,
        "fixture must produce exactly one decision"
    );
    intake
}

/// A well-formed `PROPOSAL: n` / `SUMMARY: …` response is read as a
/// proposal for that ordinal.
#[test]
fn a_well_formed_response_becomes_a_proposal() {
    let intake = one_decision_intake();
    let proposal = classify_clarification_reply(&intake, "okay, so do it", |_prompt| {
        Ok("PROPOSAL: 1\nSUMMARY: drain before rotation".to_string())
    })
    .expect("a well-formed response must classify");
    assert_eq!(proposal.ordinal, 1);
    assert_eq!(proposal.summary, "drain before rotation");
}

/// `PROPOSAL: none` — the classifier declining — yields no proposal. This is
/// the expected outcome for a genuinely ambiguous reply, not a failure.
#[test]
fn an_explicit_none_yields_no_proposal() {
    let intake = one_decision_intake();
    let proposal = classify_clarification_reply(&intake, "not sure yet", |_prompt| {
        Ok("PROPOSAL: none\nSUMMARY:".to_string())
    });
    assert!(proposal.is_none());
}

/// Anything that is not the exact two-line contract — free prose, a missing
/// `PROPOSAL:` line, explanatory padding — is "no proposal". Fail-closed:
/// this is a classifier the harness cannot force to answer correctly, so an
/// unparseable answer must never be treated as a confident one.
#[test]
fn a_malformed_response_is_treated_as_no_proposal() {
    let intake = one_decision_intake();
    for malformed in [
        "I think they mean option 1, but I'm not fully sure.",
        "SUMMARY: drain before rotation",
        "",
        "PROPOSAL: soon",
    ] {
        let response = malformed.to_string();
        let proposal =
            classify_clarification_reply(&intake, "okay, so do it", |_prompt| Ok(response));
        assert!(proposal.is_none(), "must not classify: {malformed:?}");
    }
}

/// A failed side call (backend down, timeout, …) is "no proposal" — the same
/// fail-closed default as every other classifier in this harness.
#[test]
fn a_failed_side_call_is_treated_as_no_proposal() {
    let intake = one_decision_intake();
    let proposal = classify_clarification_reply(&intake, "okay, so do it", |_prompt| {
        Err(anyhow::anyhow!("backend unreachable"))
    });
    assert!(proposal.is_none());
}

/// An empty `SUMMARY:` still yields a proposal — the ordinal is what
/// matters for locking; a filler label is supplied rather than treating a
/// blank summary as a malformed response.
#[test]
fn an_empty_summary_still_proposes_with_a_filler_label() {
    let intake = one_decision_intake();
    let proposal = classify_clarification_reply(&intake, "okay, so do it", |_prompt| {
        Ok("PROPOSAL: 1\nSUMMARY:".to_string())
    })
    .expect("an ordinal alone is still a proposal");
    assert_eq!(proposal.ordinal, 1);
    assert!(!proposal.summary.is_empty());
}

/// The prompt sent to the classifier carries the pending batch and the
/// operator's own reply text, not a generic instruction — this is the whole
/// input the classifier has to work with.
#[test]
fn the_classifier_prompt_carries_the_batch_and_the_reply() {
    let intake = one_decision_intake();
    let mut seen_prompt = String::new();
    let _ = classify_clarification_reply(&intake, "okay, so do it", |prompt| {
        seen_prompt = prompt;
        Ok("PROPOSAL: none".to_string())
    });
    assert!(seen_prompt.contains("okay, so do it"), "{seen_prompt}");
    assert!(
        seen_prompt.contains("drain before rotation"),
        "{seen_prompt}"
    );
}

/// #3546: a side call the harness makes before the model's turn (deciding
/// whether a flagged sentence needs the operator, reading an answer with no
/// ordinal) printed nothing while it ran, so a slow backend looked like a dead
/// session. While the call runs it now holds the spinner row and has told
/// lifecycle observers an inference request is in flight; the row comes free
/// when the call returns.
#[serial_test::serial(tty_arbiter)]
#[test]
fn a_side_call_shows_activity_while_it_runs() {
    use newt_core::lifecycle::LifecycleEvent;
    use newt_core::tty::{LineCaps, Sink, Spinner};
    let announced = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = announced.clone();
    let _subscription = newt_core::lifecycle::subscribe(move |envelope| {
        if matches!(envelope.event, LifecycleEvent::Thinking) {
            seen.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
    let second_writer = || Spinner::start_with_caps(LineCaps::Own, "other…", Sink::Stdout, false);

    let (row_was_held, was_announced) =
        with_side_call_activity(LineCaps::Own, SIDE_CALL_CHECKING, false, || {
            (
                second_writer().is_none(),
                announced.load(std::sync::atomic::Ordering::Relaxed),
            )
        });

    assert!(row_was_held, "the spinner row is taken while the call runs");
    assert!(was_announced, "observers were told before the call began");
    assert!(second_writer().is_some(), "the row is free once it returns");
}
