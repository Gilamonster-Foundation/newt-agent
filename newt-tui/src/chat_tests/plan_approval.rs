use super::*;
use newt_core::agentic::{PlanEntry, PromptDisposition};

/// #2424: an Act-disposition turn means the model called `enter_plan_mode`
/// mid-turn — the clamp is a LOCAL restriction layered on a turn already
/// validated for Act, so approval only needs to lift it, never re-validate
/// authority. This must hold regardless of the human-selected operating
/// mode, since the mode only decided what disposition INTAKE would have
/// picked absent a model override — the model's own mid-turn entry wins.
#[test]
fn act_disposition_is_always_model_during_act() {
    for mode in [
        OperatingMode::Chat,
        OperatingMode::Dev,
        OperatingMode::Admin,
        OperatingMode::Plan,
        OperatingMode::Diagnose,
        OperatingMode::Auto,
        OperatingMode::FullAuto,
    ] {
        assert_eq!(
            plan_entry_for_turn(PromptDisposition::Act, mode),
            PlanEntry::ModelDuringAct,
            "an Act-disposition turn is always ModelDuringAct, regardless of {mode:?}"
        );
    }
}

/// A Plan-disposition turn while the operator has `/mode plan` selected is
/// the OperatorSelected case — the operator explicitly asked for this, as
/// opposed to intake inferring it on its own.
#[test]
fn plan_disposition_under_mode_plan_is_operator_selected() {
    assert_eq!(
        plan_entry_for_turn(PromptDisposition::Plan, OperatingMode::Plan),
        PlanEntry::OperatorSelected
    );
}

/// The originally observed bug case: a Plan-disposition turn the operator
/// never asked for (their selected mode is something else entirely) means
/// intake inferred Plan on its own.
#[test]
fn plan_disposition_under_any_other_mode_is_intake_inferred() {
    for mode in [
        OperatingMode::Chat,
        OperatingMode::Dev,
        OperatingMode::Admin,
        OperatingMode::Diagnose,
        OperatingMode::Auto,
        OperatingMode::FullAuto,
    ] {
        assert_eq!(
            plan_entry_for_turn(PromptDisposition::Plan, mode),
            PlanEntry::IntakeInferred,
            "Plan disposition under {mode:?} (not /mode plan) is intake-inferred"
        );
    }
}

/// Every non-Act, non-Plan disposition (Ask/Explain/Research) is not
/// expected to reach the approval hook at all in practice — the local
/// mid-turn promotion only fires from Act, and intake only narrows to Plan
/// itself, never to these. But the classifier is total, so an unexpected
/// disposition must still fail SAFE: it is treated as needing the full
/// seeded-turn approval path (IntakeInferred), never as a same-turn resume
/// (which would be the wrong direction to fail toward, since it would let a
/// misclassified turn keep going instead of stopping for a fresh look).
#[test]
fn unexpected_dispositions_fail_safe_to_intake_inferred() {
    for disposition in [
        PromptDisposition::Ask,
        PromptDisposition::Explain,
        PromptDisposition::Research,
    ] {
        assert_eq!(
            plan_entry_for_turn(disposition, OperatingMode::Chat),
            PlanEntry::IntakeInferred,
            "{disposition:?} must fail safe, never ModelDuringAct"
        );
    }
}

/// #2424 regression: the guard must fire on the turn's own disposition, not
/// only the model-entered flag — an intake-inferred Plan turn (the original
/// bug report) never sets that flag, so keying on it alone silently skipped
/// the exact case the design exists for.
#[test]
fn a_plan_turn_that_presented_a_draft_is_asked_even_without_the_model_flag() {
    assert!(plan_approval_due(
        PromptDisposition::Plan,
        /* model_entered_plan */ false,
        /* exit_requested */ false,
        /* presented_draft */ true,
        false
    ));
}

/// A Plan turn that drafted nothing (it answered a question, say) has no
/// plan to approve and is not asked.
#[test]
fn a_plan_turn_with_no_draft_is_not_asked() {
    assert!(!plan_approval_due(
        PromptDisposition::Plan,
        false,
        false,
        /* presented_draft */ false,
        false
    ));
}

/// The model-entered case: an Act turn where the model called
/// `enter_plan_mode` and drafted is asked; an ordinary Act turn that never
/// touched Plan mode is never interrupted.
#[test]
fn model_entered_plan_with_a_draft_is_asked_and_a_plain_act_turn_is_not() {
    assert!(plan_approval_due(
        PromptDisposition::Act,
        /* model_entered_plan */ true,
        false,
        /* presented_draft */ true,
        false
    ));
    assert!(!plan_approval_due(
        PromptDisposition::Act,
        false,
        false,
        false,
        false
    ));
}

/// An explicit `exit_plan_mode` request always reaches the operator — the
/// clamp lift itself is what needs a human, draft or no draft.
#[test]
fn an_exit_request_is_always_asked() {
    assert!(plan_approval_due(
        PromptDisposition::Act,
        false,
        /* exit_requested */ true,
        /* presented_draft */ false,
        false
    ));
    assert!(plan_approval_due(
        PromptDisposition::Plan,
        false,
        true,
        false,
        false
    ));
}

/// A non-plan disposition is never a plan turn, whatever else is set —
/// `render_report` only stores a draft under Plan, so this state is not
/// reachable, but the predicate must still say no rather than assume.
#[test]
fn a_non_plan_disposition_is_not_asked_without_an_exit_request() {
    for disposition in [
        PromptDisposition::Ask,
        PromptDisposition::Explain,
        PromptDisposition::Research,
    ] {
        assert!(
            !plan_approval_due(disposition, false, false, true, false),
            "{disposition:?} is not a plan turn"
        );
    }
}

/// A Plan turn that set a multi-step plan in the harness ledger drafted a
/// plan the operator can read, so it is asked even with no `render_report`
/// draft; an Act turn's first plan reaches the hook as an exit request
/// instead, never through this flag alone.
#[test]
fn a_plan_turn_that_set_a_ledger_plan_is_asked_without_a_draft() {
    assert!(plan_approval_due(
        PromptDisposition::Plan,
        false,
        false,
        /* presented_draft */ false,
        /* set_plan_this_turn */ true,
    ));
    assert!(!plan_approval_due(
        PromptDisposition::Act,
        false,
        false,
        false,
        /* set_plan_this_turn */ true,
    ));
}

/// With no presented draft, approval seeds implementation from the ledger's
/// own `<plan>` block — the plan the operator just read.
#[test]
fn selected_target_approval_seeds_the_ledger_plan_when_no_draft_was_presented() {
    let states = ConversationModeStates::default();
    let a = objective("refactor the parser");
    states.plan.set_plan_mode(true).unwrap();
    let mut gate = ScriptedGate::new([answer("y")]);
    let block = "<plan>\nSelected source (agent data): \"packages/parser/nested/root.py\"\n✓ 1. inspect packages/parser/nested/root.py\n→ 2. repair packages/parser/nested/root.py\n</plan>";
    let effects = run_plan_approval(
        Some(&mut gate),
        PlanEntry::ModelDuringAct,
        &states.plan,
        &states.plan_draft,
        Some(&a),
        PlanApprovalSeed {
            exit_guidance: "GUIDANCE",
            ledger_plan: Some(block),
        },
        false,
    );
    assert!(!states.plan.is_plan_mode(), "clamp lifted");
    let (input, _) = effects.queued.expect("one continuation").into_input();
    let ReadOutcome::Line(text) = input else {
        panic!("a line of input")
    };
    assert!(text.contains("approved the plan below"), "{text}");
    assert!(text.contains(block), "{text}");
}

/// `/mode full-auto` answers the question for the operator: nothing is
/// asked, the clamp lifts, the seed runs, and the notice says why.
#[test]
fn full_auto_approves_without_asking() {
    let states = ConversationModeStates::default();
    let a = objective("A");
    presented_plan(&states, &a, "# plan A");
    let mut gate = ScriptedGate::new([]);
    let effects = run_plan_approval(
        Some(&mut gate),
        PlanEntry::ModelDuringAct,
        &states.plan,
        &states.plan_draft,
        Some(&a),
        PlanApprovalSeed {
            exit_guidance: "GUIDANCE",
            ledger_plan: None,
        },
        true,
    );
    assert!(gate.asked.is_empty(), "no question under full-auto");
    assert!(!states.plan.is_plan_mode(), "clamp lifted");
    assert!(effects.queued.is_some());
    assert!(
        effects.notice.contains("auto-approved"),
        "{}",
        effects.notice
    );
}

/// #2424: the seeded implementation turn carries the approved draft when
/// there is one, and ALWAYS carries the initiative exit guidance — that
/// guidance used to be `exit_plan_mode`'s own ack; this is the turn it now
/// belongs to.
#[test]
fn approval_seed_text_carries_the_plan_when_present_and_the_guidance_always() {
    let with_plan = plan_approval_seed_text(Some("# Refactor\n1. step"), "GUIDANCE");
    // The coordinate: every seeded turn starts with the registered prefix,
    // so the compaction boundary classifier recognizes it as harness-owned.
    assert!(
        with_plan.starts_with(newt_core::agentic::PLAN_APPROVAL_PREFIX),
        "{with_plan}"
    );
    assert!(with_plan.contains("Implement it now"), "{with_plan}");
    assert!(with_plan.contains("# Refactor\n1. step"), "{with_plan}");
    assert!(with_plan.contains("GUIDANCE"), "{with_plan}");

    let without = plan_approval_seed_text(None, "GUIDANCE");
    assert!(without.contains("Continue the task"), "{without}");
    assert!(!without.contains("Implement it now"), "{without}");
    assert!(without.contains("GUIDANCE"), "{without}");
}

/// The seeded turn resumes as Act by the operator's decision — even though
/// its text quotes a plan, which a fresh intake analysis could read as Plan
/// and re-clamp the very turn that was just approved.
#[test]
fn approval_intake_resumes_as_act_even_when_the_text_quotes_a_plan() {
    let lexicon = newt_core::agentic::DispositionLexicon::default();
    let text = plan_approval_seed_text(
        Some("# Plan\n1. Plan the refactor of the parser\n2. Outline the steps"),
        "guidance",
    );
    assert_eq!(
        plan_approval_intake(&text, &lexicon).disposition(),
        PromptDisposition::Act
    );
}

/// A full ledger fits the intake budget. A step's status and ordinal
/// describe that step and must not count as a second request.
#[test]
fn approving_thirty_steps_counts_each_step_once() {
    use newt_core::{SessionStepLedger, StepLedger};
    let ledger = SessionStepLedger::default();
    let steps: Vec<_> = (1..=30)
        .map(|i| format!("Check display fixture {i}"))
        .collect();
    assert_eq!(ledger.set_plan(&steps), steps.len());
    assert_eq!(ledger.advance(), Some(steps[1].clone()));
    let plan = newt_core::plan_block(&ledger).unwrap();
    let guidance = newt_core::agentic::exit_plan_mode_result(Default::default());
    let lexicon = newt_core::agentic::DispositionLexicon::default();
    let intake = |plan: &str| {
        plan_approval_intake(&plan_approval_seed_text(Some(plan), &guidance), &lexicon)
    };
    let approved = intake(&plan);
    assert_eq!(approved.disposition(), PromptDisposition::Act);
    let plain = intake(&format!("<plan>\n{}\n</plan>", steps.join("\n")));
    assert_eq!(approved.atomic_asks(), plain.atomic_asks());
}

/// The same decision holds when the seeded text itself opens collaboratively
/// (the one wording intake reads as Plan on its own): approval is the
/// operator's decision, so `resume_with` keeps Act rather than re-clamping
/// the turn.
#[test]
fn approval_intake_resumes_as_act_even_when_the_text_opens_collaboratively() {
    let lexicon = newt_core::agentic::DispositionLexicon::default();
    let text = "let's refactor the parser";
    assert_eq!(
        newt_core::agentic::PromptIntake::analyze_with(text, &lexicon).disposition(),
        PromptDisposition::Plan,
        "control: on its own this wording reads as Plan"
    );
    assert_eq!(
        plan_approval_intake(text, &lexicon).disposition(),
        PromptDisposition::Act
    );
}

// ---------------------------------------------------------------------------
// Composed approval-to-dispatch: a scripted gate drives `run_plan_approval`
// against real `PlanModeState` / `PlanDraftState`, and the queued turn is
// consumed through `PendingPlanTurn::into_input` exactly as the loop head
// does. Acceptance question: does exactly the human-authorized work proceed
// once, with the correct objective, draft, lineage, and authority?
// ---------------------------------------------------------------------------

use newt_core::agentic::{PlanDraftSink as _, PlanModeControl as _};
use newt_core::Caveats;
use newt_policy::permissions::{
    HumanQuestionOutcome, PermissionDecision, PermissionGate, PermissionRequest,
};

/// Answers each question with the next scripted outcome; records the
/// questions asked. `ask`/`refresh_caveats` must never be reached by the
/// approval path — approval is a question, not a permission grant.
struct ScriptedGate {
    outcomes: Vec<HumanQuestionOutcome>,
    asked: Vec<String>,
}

impl ScriptedGate {
    fn new(outcomes: impl IntoIterator<Item = HumanQuestionOutcome>) -> Self {
        let mut outcomes: Vec<_> = outcomes.into_iter().collect();
        outcomes.reverse();
        Self {
            outcomes,
            asked: Vec::new(),
        }
    }
}

impl PermissionGate for ScriptedGate {
    fn ask_dependency_fetch(
        &mut self,
        _prepared: &newt_policy::caveats::Caveats,
        _request: &newt_policy::permissions::PermissionRequest,
    ) -> newt_policy::permissions::PermissionDecision {
        newt_policy::permissions::PermissionDecision::Deny
    }
    fn ask(&mut self, _: &[PermissionRequest]) -> PermissionDecision {
        panic!("plan approval must never request a permission grant");
    }
    fn refresh_caveats(&mut self, _: &Caveats) -> PermissionDecision {
        panic!("plan approval must never re-mint caveats");
    }
    fn ask_question(&mut self, question: &str) -> HumanQuestionOutcome {
        self.asked.push(question.to_string());
        self.outcomes
            .pop()
            .expect("a scripted outcome per question")
    }
    fn ask_choice(
        &mut self,
        question: &str,
        options: &[newt_policy::permissions::ChoiceSpec],
    ) -> HumanQuestionOutcome {
        assert_eq!(
            options.iter().map(|o| o.id).collect::<Vec<_>>(),
            if question.contains("[y/N/") {
                vec!["no", "yes", "discuss", "abandon"]
            } else {
                vec!["yes", "no", "discuss", "abandon"]
            },
            "the plan question offers exactly its four answers, first the one a \
             blank answer means"
        );
        self.ask_question(question)
    }
}

/// `discuss` is a selection that opens one free-text follow-up; the words
/// typed there are the feedback the model receives, under the clamp.
#[test]
fn discuss_opens_one_follow_up_and_feeds_its_text_back() {
    let states = ConversationModeStates::default();
    let a = objective("A");
    presented_plan(&states, &a, "# plan A");
    let mut gate = ScriptedGate::new([answer("discuss"), answer("split transport first")]);
    let effects = approve(&mut gate, &states, PlanEntry::ModelDuringAct, Some(&a));
    assert_eq!(gate.asked.len(), 2, "{:?}", gate.asked);
    assert!(
        gate.asked[1].starts_with("What should change"),
        "{:?}",
        gate.asked
    );
    assert!(states.plan.is_plan_mode(), "the clamp stays");
    let (input, origin) = effects.queued.expect("the feedback runs next").into_input();
    let ReadOutcome::Line(text) = input else {
        panic!("a line of input")
    };
    assert_eq!(text, "split transport first");
    assert!(matches!(
        origin,
        ModelInputOrigin::OperatorPlanFeedback { .. }
    ));
}

/// #3370: exercise approval, receipt ingress and intake with in-memory state.
/// Feedback must reach the planner even when its words resemble choices.
fn assert_discussion_reaches_planner(feedback: &str) {
    for at in [
        newt_core::config::AtApproval::Implement,
        newt_core::config::AtApproval::Shepherd,
    ] {
        let states = ConversationModeStates::default();
        let prompts = newt_core::agentic::SessionPromptStore::default();
        let parent = prompts
            .begin_prompt(
                "conv-1",
                newt_core::NewPrompt::operator("refactor the parser", "refactor the parser"),
            )
            .unwrap();
        presented_plan(&states, &parent, "# plan");
        let mut gate = ScriptedGate::new([answer("discuss"), answer(feedback)]);
        let effects = run_plan_approval_with(
            Some(&mut gate),
            PlanEntry::ModelDuringAct,
            &states.plan,
            &states.plan_draft,
            Some(&parent),
            PlanApprovalSeed {
                exit_guidance: "GUIDANCE",
                ledger_plan: None,
            },
            false,
            ShepherdAt { at, hint: false },
            None,
            None,
        );
        assert_eq!(gate.asked.len(), 2);
        assert!(!effects.approved);
        assert!(states.plan.is_plan_mode());
        let (ReadOutcome::Line(text), origin) = effects.queued.unwrap().into_input() else {
            panic!("feedback must queue a planner input line")
        };
        assert_eq!(text, feedback);
        assert!(origin.is_operator());
        assert!(!implements_approved_plan(&origin));
        let context = begin_model_prompt(
            PromptIngress {
                durable: None,
                ephemeral: &prompts,
            },
            "conv-1",
            "plan feedback",
            None,
            text.as_bytes(),
            text.as_bytes(),
            &origin,
        )
        .unwrap();
        assert_eq!(
            context.submitted_prompt().model_text_utf8().unwrap(),
            feedback
        );
        assert_eq!(
            context
                .submitted_prompt()
                .receipt()
                .raw_text_utf8()
                .unwrap(),
            feedback
        );
        assert_eq!(
            context.active().root_prompt_id(),
            parent.active().root_prompt_id()
        );
        for recorded in [
            [(parent.submitted_prompt().id(), PromptDisposition::Plan)].into(),
            RecordedDispositions::default(),
        ] {
            let intake = intake_for_accepted_prompt(
                &origin,
                &text,
                None,
                &recorded,
                &newt_core::agentic::DispositionLexicon::default(),
            );
            assert_eq!(intake.disposition(), PromptDisposition::Plan, "{intake:?}");
            assert!(intake.clarification_batch().is_empty());
            assert_eq!(intake.manifest().decision_count(), 0);
            assert_eq!(
                intake.atomic_asks(),
                newt_core::agentic::PromptIntake::analyze(feedback).atomic_asks()
            );
            assert!(intake.validate().is_ok());
        }
    }
}

#[test]
fn discuss_bounce_neither_step_has_verification() {
    assert_discussion_reaches_planner(
        "The two steps are right but neither has a verify command, so nothing would check them. \
         Call update_plan again now. Copy both step texts ... and set the verify field of each \
         step to: cargo check -p newt-core --tests. Do not read or measure anything first.",
    );
}

#[test]
fn discuss_bounce_no_verification_on_either_step() {
    assert_discussion_reaches_planner(
        "Both steps are good, but this submission has no verify command on either step, so \
         nothing would check them. Call update_plan again ...",
    );
}

#[test]
fn discuss_bounce_pick_a_group_within_the_line_limit() {
    assert_discussion_reaches_planner(
        "I stopped that step: it said about 180 lines but it ran from line 5033 to past line \
         5808 ... Use this test: last line number minus first line number must be 200 or less. \
         Pick a contiguous group of functions that passes that test ..., name every function \
         ..., and give the step the verify command cargo check -p newt-core --tests. \
         Re-submit with update_plan.",
    );
}

#[test]
fn discuss_bounce_question_is_for_the_planner() {
    assert_discussion_reaches_planner("Should we use SQLite or Postgres for this plan?");
}

#[test]
fn discuss_bounce_ordinary_alternatives_still_clarify() {
    let intake = intake_for_accepted_prompt(
        &ModelInputOrigin::Operator,
        "Should we use SQLite or Postgres for this plan?",
        None,
        &RecordedDispositions::default(),
        &newt_core::agentic::DispositionLexicon::default(),
    );
    assert_eq!(intake.disposition(), PromptDisposition::Ask);
    assert_eq!(intake.manifest().pending_decision_count(), 1);
    assert!(intake.clarification_batch().contains("SQLite or Postgres"));
}

fn answer(text: &str) -> HumanQuestionOutcome {
    HumanQuestionOutcome::Answer(text.to_string())
}

fn objective(text: &str) -> newt_core::TurnPromptContext {
    newt_core::TurnPromptContext::ephemeral_operator("conv-1", text, text)
}

/// A model-entered plan turn under `objective` that saved and presented
/// `markdown`: the state the turn-end hook sees right before asking.
fn presented_plan(
    states: &ConversationModeStates,
    objective: &newt_core::TurnPromptContext,
    markdown: &str,
) -> newt_core::agentic::PresentedPlan {
    states.plan.set_plan_mode(true).unwrap();
    let noop = |_: &std::path::Path, _: &str| Ok(());
    states
        .plan_draft
        .bind("conv-1", plan_objective(Some(objective)), &noop)
        .save_draft(markdown.to_string())
        .unwrap();
    states
        .plan_draft
        .take_for_presentation(plan_objective(Some(objective)).unwrap())
        .expect("presented")
}

fn approve(
    gate: &mut ScriptedGate,
    states: &ConversationModeStates,
    entry: PlanEntry,
    parent: Option<&newt_core::TurnPromptContext>,
) -> PlanApprovalEffects {
    run_plan_approval(
        Some(gate),
        entry,
        &states.plan,
        &states.plan_draft,
        parent,
        PlanApprovalSeed {
            exit_guidance: "GUIDANCE",
            ledger_plan: None,
        },
        false,
    )
}

/// "y" → exactly one harness-origin continuation, carrying the presented
/// draft, parented to the objective it was drafted under; the clamp lifts.
#[test]
fn approval_queues_exactly_one_harness_turn_with_the_presented_plan() {
    let states = ConversationModeStates::default();
    let a = objective("refactor the parser");
    let shown = presented_plan(&states, &a, "# plan A");
    let mut gate = ScriptedGate::new([answer("y")]);

    let effects = approve(&mut gate, &states, PlanEntry::ModelDuringAct, Some(&a));

    assert_eq!(
        gate.asked,
        vec!["Approve this plan? [Y/n/discuss/abandon] "]
    );
    assert!(!states.plan.is_plan_mode(), "clamp lifted");
    assert!(effects.approved);
    assert!(!effects.switch_to_dev);
    let (input, origin) = effects.queued.expect("one continuation").into_input();
    let ReadOutcome::Line(text) = input else {
        panic!("a line of input")
    };
    assert!(text.starts_with(newt_core::agentic::PLAN_APPROVAL_PREFIX));
    assert!(text.contains(&shown.draft.markdown), "{text}");
    assert!(text.contains("GUIDANCE"));
    match origin {
        ModelInputOrigin::HarnessPlanApproval { parent, .. } => {
            assert_eq!(
                parent.active().root_prompt_id(),
                a.active().root_prompt_id()
            );
        }
        other => panic!("harness origin expected, got {other:?}"),
    }
    assert!(
        states
            .plan_draft
            .take_approved(a.active().root_prompt_id())
            .is_none(),
        "the snapshot is consumed by the one approval"
    );
}

/// Reject, cancel, exit, closed/failed input, no operator, no gate:
/// none of these queue anything, and the clamp stays. No gate outcome other
/// than a submitted answer widens what the model may do.
#[test]
fn every_non_approval_outcome_queues_nothing_and_keeps_the_clamp() {
    let outcomes = [
        answer("n"),
        HumanQuestionOutcome::InputFailed,
        HumanQuestionOutcome::Cancelled,
        HumanQuestionOutcome::ExitRequested,
        HumanQuestionOutcome::InputClosed,
        HumanQuestionOutcome::Unavailable,
    ];
    for outcome in outcomes {
        let states = ConversationModeStates::default();
        let a = objective("A");
        presented_plan(&states, &a, "# plan A");
        let mut gate = ScriptedGate::new([outcome.clone()]);
        let effects = approve(&mut gate, &states, PlanEntry::ModelDuringAct, Some(&a));
        assert!(!effects.approved, "{outcome:?} released the steps");
        assert!(effects.queued.is_none(), "{outcome:?} queued a turn");
        assert!(states.plan.is_plan_mode(), "{outcome:?} lifted the clamp");
        assert!(!effects.switch_to_dev);
        assert!(!effects.abandoned, "{outcome:?} abandoned the plan");
        assert!(effects.undecided(), "{outcome:?} left nothing to wait for");
        assert!(
            states
                .plan_draft
                .take_approved(a.active().root_prompt_id())
                .is_some(),
            "{outcome:?} must leave the snapshot for a later approval"
        );
    }
    // No gate at all.
    let states = ConversationModeStates::default();
    let a = objective("A");
    presented_plan(&states, &a, "# plan A");
    let effects = run_plan_approval(
        None,
        PlanEntry::ModelDuringAct,
        &states.plan,
        &states.plan_draft,
        Some(&a),
        PlanApprovalSeed {
            exit_guidance: "GUIDANCE",
            ledger_plan: None,
        },
        false,
    );
    assert!(effects.queued.is_none());
    assert!(states.plan.is_plan_mode());
}

/// "discuss" text → one OPERATOR-origin continuation of the same lineage,
/// the clamp stays, and the presented snapshot survives so the eventual
/// "y" (with no new draft) seeds exactly what the operator saw.
#[test]
fn discussion_preserves_lineage_clamp_and_snapshot_then_approval_seeds_it() {
    let states = ConversationModeStates::default();
    let a = objective("A");
    let shown = presented_plan(&states, &a, "# plan A");
    let mut gate = ScriptedGate::new([answer("why step 2?"), answer("yes")]);

    let effects = approve(&mut gate, &states, PlanEntry::ModelDuringAct, Some(&a));
    assert!(states.plan.is_plan_mode(), "discussion keeps the clamp");
    let (input, origin) = effects.queued.expect("the discussion turn").into_input();
    assert!(matches!(input, ReadOutcome::Line(ref t) if t == "why step 2?"));
    let ModelInputOrigin::OperatorPlanFeedback { parent } = origin else {
        panic!("operator-authored text keeps an operator origin")
    };
    assert_eq!(
        parent.active().root_prompt_id(),
        a.active().root_prompt_id()
    );

    // The discussion turn ran as a continuation (same root) and saved no
    // new draft; the operator now says yes.
    let discuss =
        newt_core::TurnPromptContext::ephemeral_operator_continuation("conv-1", "d", "d", &a)
            .unwrap();
    assert!(states
        .plan_draft
        .take_for_presentation(discuss.active().root_prompt_id())
        .is_none());
    let effects = approve(
        &mut gate,
        &states,
        PlanEntry::ModelDuringAct,
        Some(&discuss),
    );
    let (input, _) = effects
        .queued
        .expect("the implementation turn")
        .into_input();
    let ReadOutcome::Line(text) = input else {
        panic!()
    };
    assert!(text.contains(&shown.draft.markdown), "{text}");
    assert!(!states.plan.is_plan_mode());
}

/// The steer's binding case end to end: plan A presented; unrelated
/// objective B ends with `exit_plan_mode` and no B draft; the operator
/// approves. The seeded turn carries NO plan (A's must not become B's
/// input) and is parented to B, and A's snapshot remains A's.
#[test]
fn approval_under_objective_b_never_seeds_objective_a_plan() {
    let states = ConversationModeStates::default();
    let a = objective("A");
    presented_plan(&states, &a, "# plan A");

    let b = objective("B");
    states.plan.set_plan_mode(true).unwrap();
    states.plan.request_exit().unwrap();
    assert!(states
        .plan_draft
        .take_for_presentation(b.active().root_prompt_id())
        .is_none());
    let mut gate = ScriptedGate::new([answer("y")]);
    let effects = approve(&mut gate, &states, PlanEntry::ModelDuringAct, Some(&b));

    let (input, origin) = effects.queued.expect("B's continuation").into_input();
    let ReadOutcome::Line(text) = input else {
        panic!()
    };
    assert!(!text.contains("# plan A"), "A leaked into B: {text}");
    assert!(text.contains("Continue the task"), "{text}");
    let ModelInputOrigin::HarnessPlanApproval { parent, .. } = origin else {
        panic!()
    };
    assert_eq!(
        parent.active().root_prompt_id(),
        b.active().root_prompt_id()
    );
    assert!(
        states
            .plan_draft
            .take_approved(a.active().root_prompt_id())
            .is_some(),
        "A's snapshot is untouched by B's approval"
    );
}

/// A second `exit_plan_mode` + "y" after an approval cannot re-seed the
/// same plan: the snapshot was consumed, so the second seed carries none.
#[test]
fn a_repeated_exit_cannot_consume_the_approval_twice() {
    let states = ConversationModeStates::default();
    let a = objective("A");
    presented_plan(&states, &a, "# plan A");
    let mut gate = ScriptedGate::new([answer("y"), answer("y")]);

    let first = approve(&mut gate, &states, PlanEntry::ModelDuringAct, Some(&a));
    let (ReadOutcome::Line(first_text), _) = first.queued.unwrap().into_input() else {
        panic!()
    };
    assert!(first_text.contains("# plan A"));

    states.plan.set_plan_mode(true).unwrap();
    states.plan.request_exit().unwrap();
    let second = approve(&mut gate, &states, PlanEntry::ModelDuringAct, Some(&a));
    let (ReadOutcome::Line(second_text), _) = second.queued.unwrap().into_input() else {
        panic!()
    };
    assert!(
        !second_text.contains("# plan A"),
        "the approved snapshot must not be replayed: {second_text}"
    );
}

/// `/mode plan` (OperatorSelected): the question names the mode switch and
/// approval reports it; the loop applies the process-global write.
#[test]
fn operator_selected_approval_asks_about_the_mode_switch_and_requests_it() {
    let states = ConversationModeStates::default();
    let a = objective("A");
    presented_plan(&states, &a, "# plan A");
    let mut gate = ScriptedGate::new([answer("y")]);
    let effects = approve(&mut gate, &states, PlanEntry::OperatorSelected, Some(&a));
    assert_eq!(
        gate.asked,
        vec!["Approve this plan and switch to /mode dev? [Y/n/discuss/abandon] "]
    );
    assert!(effects.switch_to_dev);
    assert!(effects.queued.is_some());
}

/// No receipt for the turn (fails safe): approval lifts the clamp but
/// queues nothing — the operator's own next message starts implementation,
/// so no harness turn runs without a lineage to attach to.
#[test]
fn approval_without_a_receipt_queues_nothing() {
    let states = ConversationModeStates::default();
    states.plan.set_plan_mode(true).unwrap();
    let mut gate = ScriptedGate::new([answer("y")]);
    let effects = approve(&mut gate, &states, PlanEntry::ModelDuringAct, None);
    assert!(effects.queued.is_none());
    assert!(!states.plan.is_plan_mode());
    assert!(effects.notice.contains("Send a message"));
}

/// `exit_plan_mode` only REQUESTS: the flag is set, the clamp is untouched,
/// and the request is consumed by exactly one turn-end read.
#[test]
fn exit_plan_mode_only_requests_and_the_request_is_read_once() {
    let states = ConversationModeStates::default();
    assert!(!states.plan.exit_requested());
    states.plan.set_plan_mode(true).unwrap();
    states.plan.request_exit().unwrap();
    assert!(
        states.plan.is_plan_mode(),
        "request does not lift the clamp"
    );
    assert!(states.plan.exit_requested());
    assert!(
        states.plan.exit_requested(),
        "the loop only observes the request"
    );
    assert!(states.plan.take_exit_requested());
    assert!(!states.plan.exit_requested());
    assert!(!states.plan.take_exit_requested(), "consumed once");
    assert!(states.plan.is_plan_mode());
}

/// A queued continuation from before a boundary clear is stale: the queue
/// is a single slot the loop head drains on the very next iteration, and
/// `ConversationModeStates::clear()` (new/restore/persona) drops the draft
/// and snapshot, so nothing survives for a later objective to run.
#[test]
fn boundary_clear_leaves_no_snapshot_for_a_later_approval() {
    let states = ConversationModeStates::default();
    let a = objective("A");
    presented_plan(&states, &a, "# plan A");
    states.clear();
    assert!(!states.plan.is_plan_mode());
    assert!(states
        .plan_draft
        .take_approved(a.active().root_prompt_id())
        .is_none());
    let noop = |_: &std::path::Path, _: &str| Ok(());
    assert!(states
        .plan_draft
        .bind("conv-1", plan_objective(Some(&a)), &noop)
        .latest_draft()
        .is_none());
}

/// Recording presenter: the pane-facing render the loop performs and the
/// snapshot it prints are the same bytes — `ToolDisplay::document` is a
/// `writeln!`+flush, so rendering the snapshot's markdown directly is
/// contract-equivalent; this pins that the presented text is the draft.
#[test]
fn the_presented_snapshot_is_the_saved_markdown_byte_for_byte() {
    let states = ConversationModeStates::default();
    let a = objective("A");
    let shown = presented_plan(&states, &a, "# Title\n\n1. step one\n");
    assert_eq!(shown.draft.markdown, "# Title\n\n1. step one\n");
    assert_eq!(shown.draft.revision, 1);
}

/// PR #2799 review: choosing discuss binds the follow-up to feedback, even
/// when its verbatim text would approve or reject the separate decision prompt.
#[test]
fn discussion_2799_cannot_be_reinterpreted_as_approval_or_rejection() {
    for entry in [
        PlanEntry::ModelDuringAct,
        PlanEntry::OperatorSelected,
        PlanEntry::IntakeInferred,
    ] {
        for feedback in ["yes", "continue", "go", "no", "  yes\n"] {
            let states = ConversationModeStates::default();
            let parent = objective("A");
            presented_plan(&states, &parent, "# plan A");
            let mut gate = ScriptedGate::new([answer("discuss"), answer(feedback)]);
            let effects = approve(&mut gate, &states, entry, Some(&parent));
            assert!(
                states.plan.is_plan_mode(),
                "{entry:?}/{feedback:?}: clamp lifted"
            );
            assert!(!effects.switch_to_dev, "discussion cannot switch mode");
            let (input, origin) = effects.queued.expect("verbatim feedback turn").into_input();
            let ReadOutcome::Line(text) = input else {
                panic!("feedback line")
            };
            assert_eq!(text, feedback);
            assert!(matches!(
                origin,
                ModelInputOrigin::OperatorPlanFeedback { .. }
            ));
            assert!(
                states
                    .plan_draft
                    .take_approved(parent.active().root_prompt_id())
                    .is_some(),
                "discussion consumed approval snapshot"
            );
            assert_eq!(gate.asked.len(), 2);
        }
    }
}

/// PR #2799 review: cancelling the discussion (or losing input) cannot approve
/// the plan, discard its snapshot, or seed an implementing turn.
#[test]
fn discussion_2799_unanswered_follow_up_retains_clamp_and_snapshot() {
    for outcome in [
        HumanQuestionOutcome::Cancelled,
        HumanQuestionOutcome::Unavailable,
        HumanQuestionOutcome::InputClosed,
        HumanQuestionOutcome::ExitRequested,
        answer(""),
    ] {
        let states = ConversationModeStates::default();
        let parent = objective("A");
        presented_plan(&states, &parent, "# plan A");
        let mut gate = ScriptedGate::new([answer("discuss"), outcome.clone()]);
        let effects = approve(
            &mut gate,
            &states,
            PlanEntry::OperatorSelected,
            Some(&parent),
        );
        assert!(states.plan.is_plan_mode(), "{outcome:?}");
        assert!(!effects.switch_to_dev);
        assert!(effects.queued.is_none());
        assert!(states
            .plan_draft
            .take_approved(parent.active().root_prompt_id())
            .is_some());
        assert_eq!(gate.asked.len(), 2);
    }
}

/// Submitting a blank accepts the displayed default, including an explicit
/// /mode plan exit, and seeds one continuation from the presented snapshot.
#[test]
fn plan_default_yes_blank_approval_seeds_implementation() {
    for entry in [
        PlanEntry::IntakeInferred,
        PlanEntry::ModelDuringAct,
        PlanEntry::OperatorSelected,
    ] {
        for text in ["", "  "] {
            let states = ConversationModeStates::default();
            let parent = objective("A");
            let shown = presented_plan(&states, &parent, "# approved default");
            let mut gate = ScriptedGate::new([answer(text)]);
            let effects = approve(&mut gate, &states, entry, Some(&parent));
            assert!(!states.plan.is_plan_mode());
            assert_eq!(effects.switch_to_dev, entry == PlanEntry::OperatorSelected);
            assert!(gate.asked[0].contains("[Y/n/discuss/abandon]"));
            let (input, origin) = effects.queued.expect("one implementing turn").into_input();
            let ReadOutcome::Line(line) = input else {
                panic!("implementation line")
            };
            assert!(line.contains(&shown.draft.markdown));
            assert!(matches!(
                origin,
                ModelInputOrigin::HarnessPlanApproval { .. }
            ));
            assert!(states
                .plan_draft
                .take_approved(parent.active().root_prompt_id())
                .is_none());
        }
    }
}

/// Ground the plan panel's clear-on-replacement test in a real saved
/// conversation. Re-approval can finish without another turn being saved.
#[test]
fn abandoning_clears_live_and_resumable_steps_without_removing_the_explanation() {
    use newt_core::{ConversationStore, SessionStepLedger, StepLedger};
    let temp = tempfile::tempdir().unwrap();
    let store = ConversationStore::new(temp.path().join("state"), temp.path(), 100).unwrap();
    let id = store.create("Plan review", None).unwrap();
    store
        .append_turn(&id, "plan this", "Detailed explanation")
        .unwrap();
    let states = ConversationModeStates::default();
    let parent = objective("plan this");
    presented_plan(&states, &parent, "# Review");
    let ledger = SessionStepLedger::default();
    ledger.set_plan(&[
        "inspect".into(),
        "edit".into(),
        "test".into(),
        "report".into(),
    ]);
    let saved = ledger.snapshot();
    store.update_plan_snapshot(&id, &saved).unwrap();
    for choice in ["n", "abandon"] {
        let mut gate = ScriptedGate::new([answer(choice)]);
        let effects = approve(&mut gate, &states, PlanEntry::ModelDuringAct, Some(&parent));
        effects
            .apply_abandonment(&states, &ledger, Some((&store, &id)))
            .unwrap();
        if choice == "n" {
            assert_eq!(ledger.snapshot(), saved);
            assert_eq!(store.load(&id).unwrap().plan, saved);
        }
    }
    assert_eq!(ledger.count(), 0, "an abandoned plan is still in the panel");
    assert!(newt_core::plan_block(&ledger).is_none());
    let record = store.load(&id).unwrap();
    assert_eq!(record.plan, newt_core::PlanSnapshot::default());
    assert_eq!(record.turns.len(), 1);
    assert_eq!(record.turns[0].assistant, "Detailed explanation");
}

/// #3648: `abandon` (or its key `a`) leaves plan mode, queues nothing,
/// requests no mode switch for non-OperatorSelected entries, and clears the
/// presented snapshot so nothing is seeded later.
#[test]
fn abandon_leaves_plan_mode_with_nothing_queued() {
    for entry in [
        PlanEntry::IntakeInferred,
        PlanEntry::ModelDuringAct,
        PlanEntry::OperatorSelected,
    ] {
        for answer_text in ["abandon", "a"] {
            let states = ConversationModeStates::default();
            let parent = objective("A");
            presented_plan(&states, &parent, "# plan A");
            let mut gate = ScriptedGate::new([answer(answer_text)]);
            let effects = approve(&mut gate, &states, entry, Some(&parent));
            assert!(!effects.approved);
            assert!(
                !states.plan.is_plan_mode(),
                "{entry:?}/{answer_text}: plan mode must be left"
            );
            assert!(
                effects.queued.is_none(),
                "{entry:?}/{answer_text}: nothing may be queued"
            );
            assert!(
                !effects.switch_to_dev,
                "{entry:?}/{answer_text}: must not switch to dev"
            );
            // #3648: only the operator's own `/mode plan` asks for a mode
            // switch at the question, so only it requests a way back to chat.
            assert_eq!(
                effects.switch_to_chat,
                entry == PlanEntry::OperatorSelected,
                "{entry:?}/{answer_text}: chat switch request"
            );
            assert!(
                effects.abandoned,
                "{entry:?}/{answer_text}: abandon must flag the effect"
            );
            assert!(
                states
                    .plan_draft
                    .take_approved(parent.active().root_prompt_id())
                    .is_none(),
                "{entry:?}/{answer_text}: snapshot must be cleared"
            );
        }
    }
}

/// #2881: an Act turn armed the Plan clamp (plan-before-act) and nothing
/// approved it; the next fresh operator prompt is narrowed to Plan by that
/// carried clamp. The operator set no mode, so the card must not say one did,
/// and must say a plan is still awaiting the operator's approval.
#[test]
fn a_carried_plan_clamp_card_names_the_pending_plan_not_an_operator_mode() {
    let states = ConversationModeStates::default();
    states.plan.set_plan_mode(true).unwrap();
    let plan_mode_active = states.plan.is_active();
    let mut recorded = RecordedDispositions::new();
    let lexicon = newt_core::agentic::DispositionLexicon::default();
    let (mut intake, _) = comprehend_accepted_prompt(
        &ModelInputOrigin::Operator,
        "Implement the parser change.",
        None,
        None,
        &mut recorded,
        &lexicon,
        |_| (OperatingMode::Plan, OperatingMode::Plan),
    );
    attribute_carried_plan_clamp(&mut intake, OperatingMode::Dev, plan_mode_active);
    assert_eq!(intake.disposition(), PromptDisposition::Plan);
    let card = intake.model_card();
    assert!(
        !card.contains("a session mode the operator set"),
        "the operator set no mode: {card}"
    );
    assert!(
        card.contains("a plan from an earlier turn is still awaiting the operator's approval"),
        "{card}"
    );
    assert!(card.contains("The operator did not set a mode."), "{card}");
}

/// The operator's own `/mode plan` keeps the session-policy attribution even
/// when the model also entered the plan phase.
#[test]
fn an_operator_mode_plan_card_keeps_the_session_mode_attribution() {
    let mut intake = newt_core::agentic::PromptIntake::analyze("Implement the parser change.");
    intake.enforce_read_only(PromptDisposition::Plan);
    attribute_carried_plan_clamp(&mut intake, OperatingMode::Plan, true);
    let card = intake.model_card();
    assert!(card.contains("a session mode the operator set"), "{card}");
    assert!(!card.contains("awaiting the operator's approval"), "{card}");
}

#[cfg(feature = "rich-tui")]
fn repair_approval_route(
    answers: impl IntoIterator<Item = HumanQuestionOutcome>,
    needs_edit: bool,
) -> PlanApprovalRoute {
    use crate::shepherd_run::SeatValidation;
    use newt_core::config::SeatModel;
    use std::cell::{Cell, RefCell};

    let answers = RefCell::new(answers.into_iter());
    let fixed = Cell::new(false);
    let ask = |_: &newt_core::interaction_surface::SurfaceInteraction| {
        answers.borrow_mut().next().expect("repair prompt")
    };
    crate::seat_picker::repair_loop(
        || {
            let settled = needs_edit && fixed.get();
            SeatValidation {
                seats: [
                    settled
                        .then(SeatModel::default)
                        .ok_or_else(|| "choose coder backend".into()),
                    Ok(SeatModel::default()),
                ],
                flock: settled
                    .then(|| {
                        let route = |name: &str| newt_core::config::BackendOverride {
                            name: Some(name.into()),
                            model: Some(format!("{name}-model")),
                            ..Default::default()
                        };
                        (
                            newt_core::agentic::shepherd::Roles::bundled(),
                            Vec::new(),
                            newt_core::agentic::shepherd::SeatRoutes {
                                coder: route("approved-coder"),
                                reviewer: route("approved-reviewer"),
                                destinations: [
                                    Some("coder-destination".into()),
                                    Some("reviewer-destination".into()),
                                ],
                            },
                        )
                    })
                    .ok_or_else(|| "coder cannot start".into()),
            }
        },
        &ask,
        |field| {
            assert_eq!(field, crate::settings_form::Field::ShepherdCoder);
            fixed.set(true);
            vec!["Coder updated".into()]
        },
    )
    .into()
}

#[cfg(feature = "rich-tui")]
fn awaiting_flock<'a>(
    states: &'a ConversationModeStates,
    parent: &'a newt_core::TurnPromptContext,
) -> PlanApprovalRequest<'a> {
    PlanApprovalRequest {
        states,
        entry: PlanEntry::ModelDuringAct,
        parent: Some(parent),
        seed: PlanApprovalSeed {
            exit_guidance: "GUIDANCE",
            ledger_plan: None,
        },
        file_limited: false,
        lift_proposed: false,
        auto_approve: false,
        shepherd: ShepherdAt {
            at: newt_core::config::AtApproval::Shepherd,
            hint: false,
        },
    }
}

#[cfg(feature = "rich-tui")]
#[test]
fn cancelled_repair_preserves_the_presented_plan_and_stopped_flock_until_real_approval() {
    let states = ConversationModeStates::default();
    let parent = objective("extract parser");
    let shown = presented_plan(&states, &parent, "# approved candidate");
    let stopped = crate::shepherd_run::Stopped {
        checkout: Some(("/ws".into(), "approved-anchor".into())),
        tip: Some("landed".into()),
        ..Default::default()
    };
    states.set_stopped_run(Some(stopped.clone()));
    let mut gate = ScriptedGate::new([]);
    let (effects, start) = finish_plan_approval(
        Some(&mut gate),
        awaiting_flock(&states, &parent),
        repair_approval_route([HumanQuestionOutcome::Cancelled], false),
        || panic!("cancellation cannot resolve a checkout"),
        || panic!("cancellation cannot derive acting authority"),
    );
    assert!(gate.asked.is_empty());
    assert!(effects.queued.is_none() && start.is_none() && !effects.switch_to_dev);
    assert!(states.plan.is_plan_mode());
    assert_eq!(states.stopped_run(), Some(stopped.clone()));
    // #3674: a repair menu closed without a choice owes a decision too.
    assert_eq!(
        floor_event(&states.plan),
        newt_core::lifecycle::LifecycleEvent::AwaitingDecision
    );

    let mut gate = ScriptedGate::new([answer("n")]);
    let (effects, start) = finish_plan_approval(
        Some(&mut gate),
        awaiting_flock(&states, &parent),
        repair_approval_route([answer("1"), answer("3")], true),
        || Ok(crate::shepherd_run::approved_test_checkout()),
        || panic!("validating repaired seats does not confer acting authority"),
    );
    assert_eq!(gate.asked.len(), 1);
    assert!(effects.queued.is_none() && start.is_none());
    assert!(states.plan.is_plan_mode());
    assert_eq!(states.stopped_run(), Some(stopped));
    assert_eq!(
        floor_event(&states.plan),
        newt_core::lifecycle::LifecycleEvent::AwaitingDecision
    );

    let mut gate = ScriptedGate::new([answer("y")]);
    let (effects, start) = finish_plan_approval(
        Some(&mut gate),
        awaiting_flock(&states, &parent),
        repair_approval_route([answer("1"), answer("3")], true),
        || Ok(crate::shepherd_run::approved_test_checkout()),
        newt_core::Caveats::top,
    );
    let start = start.expect("explicitly approved flock");
    assert_eq!(
        floor_event(&states.plan),
        newt_core::lifecycle::LifecycleEvent::Waiting
    );
    assert!(effects.queued.is_none() && states.plan.is_plan_mode());
    assert!(start.checks_approved);
    assert_eq!(start.base.as_deref(), Some("landed"));
    assert_eq!(start.checkout.anchor, "approved-anchor");
    assert_eq!(start.checkout.start, "approved-start");
    assert!(states.stopped_run().is_none());
    assert_eq!(
        start.parent.active().root_prompt_id(),
        parent.active().root_prompt_id()
    );
    let snapshot = &start.seated.2;
    assert_eq!(snapshot.coder.name.as_deref(), Some("approved-coder"));
    assert_eq!(
        snapshot.reviewer.model.as_deref(),
        Some("approved-reviewer-model")
    );
    assert_eq!(
        snapshot.destinations[0].as_deref(),
        Some("coder-destination")
    );
    let retained = states
        .plan_draft
        .take_approved(parent.active().root_prompt_id())
        .unwrap();
    assert_eq!(retained.draft.markdown, shown.draft.markdown);
    assert_eq!(retained.draft.revision, shown.draft.revision);
}

#[cfg(feature = "rich-tui")]
#[test]
fn choosing_this_session_still_requires_approval_to_issue_a_continuation() {
    let states = ConversationModeStates::default();
    let prompts = newt_core::agentic::SessionPromptStore::default();
    let parent = prompts
        .begin_prompt(
            "conv-1",
            newt_core::NewPrompt::operator("repair transport", "repair transport"),
        )
        .unwrap();
    let shown = presented_plan(&states, &parent, "# transport plan");
    let stopped = crate::shepherd_run::Stopped {
        checkout: Some(("/ws".into(), "approved-anchor".into())),
        tip: Some("landed".into()),
        ..Default::default()
    };
    states.set_stopped_run(Some(stopped.clone()));
    let mut gate = ScriptedGate::new([HumanQuestionOutcome::Cancelled]);
    let (effects, start) = finish_plan_approval(
        Some(&mut gate),
        awaiting_flock(&states, &parent),
        repair_approval_route([answer("3")], false),
        || panic!("fallback cannot resolve a flock checkout"),
        || panic!("fallback cannot launch a flock"),
    );
    assert_eq!(gate.asked.len(), 1);
    assert!(effects.queued.is_none() && start.is_none());
    assert!(states.plan.is_plan_mode());
    assert_eq!(states.stopped_run(), Some(stopped));

    let mut gate = ScriptedGate::new([answer("y")]);
    let (effects, start) = finish_plan_approval(
        Some(&mut gate),
        awaiting_flock(&states, &parent),
        repair_approval_route([answer("3")], false),
        || panic!("solo approval cannot resolve a flock checkout"),
        || panic!("solo approval cannot launch a flock"),
    );
    assert!(start.is_none() && states.stopped_run().is_none());
    assert!(!states.plan.is_plan_mode());
    let (ReadOutcome::Line(line), origin) = effects.queued.expect("separate approval").into_input()
    else {
        panic!("implementation continuation");
    };
    assert!(line.contains(&shown.draft.markdown));
    let continuation = begin_model_prompt(
        PromptIngress {
            durable: None,
            ephemeral: &prompts,
        },
        "conv-1",
        "plan approval",
        None,
        line.as_bytes(),
        line.as_bytes(),
        &origin,
    )
    .unwrap();
    assert_eq!(
        continuation.active().root_prompt_id(),
        parent.active().root_prompt_id()
    );
    assert!(continuation
        .submitted_prompt()
        .receipt()
        .raw_text_utf8()
        .unwrap()
        .contains(&shown.draft.markdown));

    let ModelInputOrigin::HarnessPlanApproval {
        parent: origin_parent,
        turn: HarnessPlanTurn::Implement,
    } = origin
    else {
        panic!("expected an approval continuation");
    };
    assert_eq!(
        origin_parent.active().root_prompt_id(),
        parent.active().root_prompt_id()
    );
    assert!(states
        .plan_draft
        .take_approved(parent.active().root_prompt_id())
        .is_none());
}

#[cfg(feature = "rich-tui")]
#[test]
fn full_auto_flock_keeps_its_standing_approval_without_a_human_check_receipt() {
    let states = ConversationModeStates::default();
    let parent = objective("automatic flock");
    presented_plan(&states, &parent, "# automatic plan");
    let mut request = awaiting_flock(&states, &parent);
    request.auto_approve = true;
    let mut gate = ScriptedGate::new([]);
    let (effects, start) = finish_plan_approval(
        Some(&mut gate),
        request,
        PlanApprovalRoute::Flock(Box::new((
            newt_core::agentic::shepherd::Roles::bundled(),
            Vec::new(),
            newt_core::agentic::shepherd::SeatRoutes::default(),
        ))),
        || Ok(crate::shepherd_run::approved_test_checkout()),
        newt_core::Caveats::top,
    );
    assert!(gate.asked.is_empty());
    assert!(effects.approved);
    assert!(effects.queued.is_none() && states.plan.is_plan_mode());
    assert!(!start.expect("standing flock approval").checks_approved);
}

#[cfg(feature = "rich-tui")]
#[test]
fn repaired_seats_still_need_a_resolved_checkout_before_flock_approval() {
    let states = ConversationModeStates::default();
    let parent = objective("review the pull request");
    presented_plan(&states, &parent, "# investigate");
    let request = awaiting_flock(&states, &parent);
    let mut gate = ScriptedGate::new([]);
    let (effects, start) = finish_plan_approval(
        Some(&mut gate),
        request,
        repair_approval_route([answer("1"), answer("3")], true),
        || Err("the PR head is not available locally".into()),
        || panic!("a flock without a resolved checkout cannot act"),
    );
    assert!(start.is_none() && states.plan.is_plan_mode());
    assert!(gate.asked.is_empty());
    let turn = effects.queued.expect("one checkout clarification");
    assert_eq!(turn.kind, PlanTurnKind::ShepherdReturn);
    assert_eq!(
        turn.parent.active().root_prompt_id(),
        parent.active().root_prompt_id()
    );
    assert!(turn.text.contains("the PR head is not available locally"));
}

/// A stopped run already filled the slot that remembered the correction, so
/// a plan refused after a stop left the session idle with no turn queued.
#[cfg(feature = "rich-tui")]
#[test]
fn a_plan_refused_after_a_stopped_run_is_corrected_once() {
    let states = ConversationModeStates::default();
    let parent = objective("test the display");
    presented_plan(&states, &parent, "# test it");
    let checkout = Some(("/ws".to_string(), "outer".to_string()));
    states.set_stopped_run(Some(crate::shepherd_run::Stopped {
        checkout: checkout.clone(),
        ..Default::default()
    }));
    let refused = || Err("Step 2 needs a verify command.".to_string());
    let ask = |gate: Option<&mut ScriptedGate>, file_limited| {
        let mut request = awaiting_flock(&states, &parent);
        request.file_limited = file_limited;
        request.auto_approve = true;
        finish_plan_approval(
            gate.map(|gate| gate as &mut dyn PermissionGate),
            request,
            repair_approval_route([answer("1"), answer("3")], true),
            refused,
            || panic!("no members start"),
        )
    };
    let mut silent = ScriptedGate::new([]);
    let (effects, start) = ask(Some(&mut silent), true);
    assert!(start.is_none() && effects.queued.is_some());

    // #4067: the same refusal again is a question, in full-auto as well.
    let mut gate = ScriptedGate::new([answer("")]);
    let (effects, start) = ask(Some(&mut gate), true);
    assert!(start.is_none() && effects.queued.is_none());
    for said in [
        "still can't start",
        "Step 2 needs",
        "without the limit",
        "[y/N/",
    ] {
        assert!(gate.asked[0].contains(said), "{said}: {}", gate.asked[0]);
    }
    assert!(!effects.file_limit_lifted);
    // Asked once, so the next plan gets a correction turn of its own.
    let stopped = states.stopped_run().unwrap();
    assert!(stopped.checkout == checkout && !stopped.corrected);

    // Nobody to ask: no members, no work, and the ways out are named.
    states.set_stopped_run(Some(crate::shepherd_run::Stopped {
        corrected: true,
        ..stopped
    }));
    let (effects, start) = ask(None, true);
    assert!(start.is_none() && effects.queued.is_none());
    assert!(effects.notice.contains("/plan clear"), "{}", effects.notice);

    // A yes works here. With no list there is no limit to lift.
    for (file_limited, lifted) in [(false, false), (true, true)] {
        states.set_stopped_run(Some(crate::shepherd_run::Stopped {
            corrected: true,
            ..Default::default()
        }));
        let mut gate = ScriptedGate::new([answer("y")]);
        let (effects, start) = ask(Some(&mut gate), file_limited);
        assert!(start.is_none() && effects.queued.is_some());
        assert_eq!(effects.file_limit_lifted, lifted);
    }
}

/// #3834. The approval window used to hide the repository default behind
/// "no explicit check", even when the host would run it after approval.
#[cfg(feature = "rich-tui")]
#[test]
fn scoped_coding_dialog_names_the_bound_hosts_command() {
    use newt_core::agentic::shepherd::{Roles, SeatRoutes};
    let states = ConversationModeStates::default();
    let parent = objective("trim parser");
    presented_plan(&states, &parent, "# trim parser");
    let mut request = awaiting_flock(&states, &parent);
    request.file_limited = true;
    let mut gate = ScriptedGate::new([answer("n")]);
    let plan: newt_core::PlanSnapshot = serde_json::from_value(serde_json::json!({
        "target_paths":["f"],
        "steps":[
            {"description":"Edit f","status":"Active"},
            {"description":"Finish f","status":"Todo","verify":"test -f f"},
            {"description":"Report the result to the operator","status":"Todo"}
        ]
    }))
    .unwrap();
    let (_, start) = finish_plan_approval(
        Some(&mut gate),
        request,
        PlanApprovalRoute::Flock(Box::new((Roles::bundled(), vec![], SeatRoutes::default()))),
        || {
            crate::shepherd_run::checkout_for_approval(
                crate::shepherd_run::approved_test_checkout().host,
                std::path::Path::new("/ws"),
                &plan,
                &parent,
                &newt_core::Caveats::top(),
                None,
                &Roles::bundled().coder,
            )
        },
        newt_core::Caveats::top,
    );
    assert!(start.is_none());
    assert_eq!(gate.asked.len(), 1);
    assert!(gate.asked[0].contains(r#"Step 1 · "just test --lib""#));
    assert!(gate.asked[0].contains(r#"Step 2 · "test -f f""#));
    let outside = "Step 3 · this session does it, not held to those files: Report the result";
    assert!(gate.asked[0].contains(outside), "{}", gate.asked[0]);
}

/// #3834. A blank step check used to hide the default in the transcript.
/// The default runs on the host even if it resembles a publication check.
#[test]
fn scoped_coding_notices_keep_the_original_step_owners() {
    let plan: newt_core::PlanSnapshot = serde_json::from_value(serde_json::json!({
        "target_paths":["f"],
        "steps":[{"description":"Edit f","status":"Active","verify":"  "}]
    }))
    .unwrap();
    let (lines, _) = plan_check_notices(&plan, Some("git status"), None, true, true);
    let text = lines.join("\n");
    assert!(text.contains(r#"step-1: "git status""#), "{text}");
    assert!(!text.contains("main session"), "{text}");
}

/// #3834. A missing check belongs to the plan, not to checkout selection.
/// Correct the command before asking for a decision.
#[cfg(feature = "rich-tui")]
#[test]
fn scoped_coding_missing_check_asks_the_planner_for_a_command() {
    let states = ConversationModeStates::default();
    let parent = objective("trim parser");
    let mut request = awaiting_flock(&states, &parent);
    request.file_limited = true;
    let mut gate = ScriptedGate::new([]);
    let (effects, start) = finish_plan_approval(
        Some(&mut gate),
        request,
        PlanApprovalRoute::Flock(Box::new((
            newt_core::agentic::shepherd::Roles::bundled(),
            vec![],
            newt_core::agentic::shepherd::SeatRoutes::default(),
        ))),
        || Err("Step 2 needs a verify command.".into()),
        || panic!("no approval"),
    );
    assert!(gate.asked.is_empty() && start.is_none());
    assert!(states.plan.is_plan_mode());
    let advice = effects.queued.expect("one correction").text;
    assert!(advice.contains("Step 2 needs a verify command."));
    assert!(!advice.contains("checkout"), "{advice}");
}

/// #3834. A disabled or unavailable worker cannot release a file-limited
/// task to the general session, even when automatic approval is enabled.
#[cfg(feature = "rich-tui")]
#[test]
fn scoped_approval_cannot_fall_through_to_this_session() {
    use newt_core::agentic::PlanModeControl as _;
    let states = ConversationModeStates::default();
    let parent = objective("trim parser");
    let mut request = awaiting_flock(&states, &parent);
    request.auto_approve = true;
    request.file_limited = true;
    let (effects, start) = finish_plan_approval(
        None,
        request,
        PlanApprovalRoute::ThisSession,
        || panic!("no checkout"),
        || panic!("no grant"),
    );
    assert!(start.is_none() && effects.queued.is_none());
    assert!(states.plan.is_plan_mode());
    assert!(effects.notice.contains("No work started"));
    // The flock may be off on purpose: the other way out is named too.
    assert!(effects.notice.contains("/mode dev"), "{}", effects.notice);
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:44 EST | Date: 2026-12-27

/// #4060. With the flock turned off, a plan with a file list was refused and
/// nothing was asked. A person decides, in every mode, and only an approval
/// drops the list.
#[cfg(feature = "rich-tui")]
#[test]
fn a_file_list_without_a_flock_is_the_operators_to_lift() {
    use newt_core::agentic::PlanModeControl as _;
    for auto_approve in [false, true] {
        for (reply, lifted) in [
            (answer("y"), true),
            (answer("n"), false),
            (answer(""), false),
            (HumanQuestionOutcome::Cancelled, false),
        ] {
            let states = ConversationModeStates::default();
            let parent = objective("trim parser");
            states.plan.set_plan_mode(true).unwrap();
            states.set_stopped_run(Some(crate::shepherd_run::Stopped {
                checkout: None,
                tip: Some("abc123".into()),
                corrected: false,
            }));
            let mut request = awaiting_flock(&states, &parent);
            request.shepherd = ShepherdAt {
                at: newt_core::config::AtApproval::Implement,
                hint: true,
            };
            request.file_limited = true;
            request.auto_approve = auto_approve;
            let mut gate = ScriptedGate::new([reply]);
            let (effects, start) = finish_plan_approval(
                Some(&mut gate),
                request,
                PlanApprovalRoute::ThisSession,
                || panic!("no checkout"),
                || panic!("no grant"),
            );
            assert_eq!(gate.asked.len(), 1, "full-auto still asks");
            for said in [
                "which files may change",
                "/flock shepherd on",
                "abc123",
                "[y/N/",
            ] {
                assert!(gate.asked[0].contains(said), "{said}: {}", gate.asked[0]);
            }
            assert!(start.is_none());
            assert_eq!(effects.file_limit_lifted, lifted);
            assert_eq!(states.plan.is_plan_mode(), !lifted);
            assert_eq!(states.stopped_run().is_some(), !lifted);
            assert_eq!(
                effects
                    .queued
                    .is_some_and(|turn| turn.text.contains("operator lifted")),
                lifted
            );
        }
    }
    // Shepherding is on and a seat is broken: turning it on again is no help.
    let states = ConversationModeStates::default();
    let parent = objective("trim parser");
    let mut request = awaiting_flock(&states, &parent);
    request.file_limited = true;
    let mut gate = ScriptedGate::new([answer("n")]);
    finish_plan_approval(
        Some(&mut gate),
        request,
        PlanApprovalRoute::ThisSession,
        || panic!("no checkout"),
        || panic!("no grant"),
    );
    assert!(gate.asked[0].contains("/settings shepherd-coder"));
    assert!(!gate.asked[0].contains("/flock shepherd on"));
}

/// #4060: lifting the limit keeps every step and its progress, and the turn
/// that implements the plan is not told of a list.
#[test]
fn lifting_a_file_list_keeps_the_steps_and_their_progress() {
    let plan: newt_core::PlanSnapshot = serde_json::from_value(serde_json::json!({
        "steps": [
            {"description": "Fix the parser", "status": "Done"},
            {"description": "Trim the input", "status": "Active", "verify": "cargo test"}
        ],
        "target_paths": ["src/parser.rs"]
    }))
    .unwrap();
    let (unlimited, block) = without_file_limit(&plan).unwrap();
    let block = block.unwrap();
    assert!(unlimited.target_paths.is_none());
    assert_eq!(unlimited.steps, plan.steps);
    assert!(block.contains("Trim the input") && block.contains("cargo test"));
    assert!(!block.contains("src/parser.rs"), "{block}");
    assert!(without_file_limit(&unlimited).is_none(), "asked only once");

    // #4062: only a yes changes the list. Anything else drops the request.
    let asked = newt_core::PlanSnapshot {
        lift_target_paths: true,
        ..plan.clone()
    };
    let yes = PlanApprovalEffects {
        file_limit_lifted: true,
        ..Default::default()
    };
    assert_eq!(plan_after_question(&asked, &yes), Some(unlimited));
    let no = PlanApprovalEffects::default();
    assert_eq!(plan_after_question(&asked, &no), Some(plan.clone()));
    assert_eq!(plan_after_question(&plan, &no), None);
}

/// #4062: the planner can ask to drop the list, with the flock on or off. The
/// question says who asks, and nothing but a yes drops it.
#[cfg(feature = "rich-tui")]
#[test]
fn a_planner_that_asks_to_drop_the_list_needs_the_operators_yes() {
    for (reply, lifted) in [(answer("y"), true), (answer(""), false)] {
        let states = ConversationModeStates::default();
        let parent = objective("trim parser");
        let mut request = awaiting_flock(&states, &parent);
        request.file_limited = true;
        request.lift_proposed = true;
        request.auto_approve = true;
        let mut gate = ScriptedGate::new([reply]);
        let (effects, start) = finish_plan_approval(
            Some(&mut gate),
            request,
            PlanApprovalRoute::ThisSession,
            || panic!("no checkout"),
            || panic!("no grant"),
        );
        assert!(gate.asked[0].contains("The planner asks to remove"));
        assert!(!gate.asked[0].contains("To keep the limit"));
        assert!(start.is_none());
        assert_eq!(effects.file_limit_lifted, lifted);
    }
}

/// #4062: a plan without a list also says where landed steps are, and so does
/// the turn that implements the rest. Approving it lifts nothing.
#[cfg(feature = "rich-tui")]
#[test]
fn leaving_landed_flock_steps_behind_is_said_before_and_after_approval() {
    let states = ConversationModeStates::default();
    let parent = objective("trim parser");
    states.set_stopped_run(Some(crate::shepherd_run::Stopped {
        checkout: None,
        tip: Some("abc123".into()),
        corrected: false,
    }));
    let mut request = awaiting_flock(&states, &parent);
    request.shepherd = ShepherdAt::OFF;
    let mut gate = ScriptedGate::new([answer("y")]);
    let (effects, _) = finish_plan_approval(
        Some(&mut gate),
        request,
        PlanApprovalRoute::ThisSession,
        || panic!("no checkout"),
        || panic!("no grant"),
    );
    assert!(gate.asked[0].contains("abc123"), "{}", gate.asked[0]);
    assert!(!gate.asked[0].contains("limits which files"));
    assert!(!effects.file_limit_lifted);
    assert!(effects.queued.unwrap().text.contains("abc123"));
}

/// #4062: live, two of four steps were done, the operator turned the flock
/// off, and nothing asked about the plan that waited.
#[test]
fn turning_shepherding_off_asks_again_about_the_plan_that_waits() {
    use newt_core::agentic::PlanModeControl as _;
    use newt_core::config::ShepherdSetting::{Off, On};
    let plan: newt_core::PlanSnapshot = serde_json::from_value(serde_json::json!({
        "steps": [
            {"description": "Fix the parser", "status": "Done"},
            {"description": "Trim the input", "status": "Active", "verify": "cargo test"}
        ],
        "target_paths": ["src/parser.rs"]
    }))
    .unwrap();
    let states = ConversationModeStates::default();
    states.plan.set_plan_mode(true).unwrap();
    let waiting = WaitingPlan {
        entry: PlanEntry::ModelDuringAct,
        asked_under: On,
        conversation: "c1".into(),
    };
    let asks =
        |now, conversation, plan: &_| waiting.asks_again(now, conversation, plan, &states, true);
    assert!(asks(Off, "c1", &plan));
    assert!(!asks(On, "c1", &plan), "unchanged, so asked only once");
    assert!(!asks(Off, "c2", &plan), "another conversation's plan");
    let mut finished = plan.clone();
    finished.steps[1].status = newt_core::StepStatus::Done;
    assert!(!asks(Off, "c1", &finished));
    // One open step and no list: a flock would not have taken it either.
    let (unlimited, _) = without_file_limit(&plan).unwrap();
    assert!(!asks(Off, "c1", &unlimited));
    // Turned back on, the same plan can go to the flock after all.
    let off = WaitingPlan {
        asked_under: Off,
        ..waiting.clone()
    };
    assert!(off.asks_again(On, "c1", &plan, &states, true));
    // `/mode dev` left plan mode, so the plan no longer waits.
    states.plan.set_plan_mode(false).unwrap();
    assert!(!waiting.asks_again(Off, "c1", &plan, &states, true));
    // A plan made under `/mode plan` sets no clamp, and its answer was no.
    states.plan.set_undecided(true);
    assert!(waiting.asks_again(Off, "c1", &plan, &states, true));
}

/// #3674: a declined plan left the lane idle under its read-only clamp, so
/// the next brief ran 48 rounds of reads. Until the plan is settled the floor
/// announces a decision is owed, whichever way it is then settled.
#[test]
fn an_undecided_plan_holds_the_floor_as_blocked_until_it_is_settled() {
    use newt_core::lifecycle::LifecycleEvent;
    let states = ConversationModeStates::default();
    let a = objective("A");
    presented_plan(&states, &a, "# plan A");
    assert_eq!(floor_event(&states.plan), LifecycleEvent::Waiting);
    for (reply, floor) in [
        ("n", LifecycleEvent::AwaitingDecision),
        ("y", LifecycleEvent::Waiting),
        ("n", LifecycleEvent::AwaitingDecision),
        ("abandon", LifecycleEvent::Waiting),
    ] {
        let mut gate = ScriptedGate::new([answer(reply)]);
        let effects = approve(&mut gate, &states, PlanEntry::ModelDuringAct, Some(&a));
        states.plan.set_undecided(effects.undecided());
        assert_eq!(floor_event(&states.plan), floor, "after {reply:?}");
    }
    // A clamped turn leaves the decision owed. An acting one replaces it.
    states.plan.set_undecided(true);
    states.plan.begin_turn(PromptDisposition::Plan);
    assert_eq!(floor_event(&states.plan), LifecycleEvent::AwaitingDecision);
    // #3440: the operator's answer about shepherd mode, in a turn that refines
    // the plan, decides nothing about the plan itself.
    {
        use newt_core::agentic::PlanModeControl as _;
        use newt_core::config::ShepherdSetting::{Off, On};
        let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
        states.plan.start_shepherd_turn(Some(Off));
        states.plan.decline_shepherd(On);
        assert_eq!(floor_event(&states.plan), LifecycleEvent::AwaitingDecision);
        states.plan.set_shepherd(On).unwrap();
        assert_eq!(floor_event(&states.plan), LifecycleEvent::AwaitingDecision);
    }
    states.plan.begin_turn(PromptDisposition::Act);
    assert_eq!(floor_event(&states.plan), LifecycleEvent::Waiting);
    states.plan.start_shepherd_turn(None);
    assert_eq!(floor_event(&states.plan), LifecycleEvent::Waiting);
    // An explicit `/mode` or a new conversation clears the plan state.
    states.plan.set_undecided(true);
    states.plan.clear();
    assert_eq!(floor_event(&states.plan), LifecycleEvent::Waiting);
}

/// Words for the planner queue its next turn, so nothing is owed yet.
#[test]
fn a_discussed_plan_is_not_blocked() {
    let states = ConversationModeStates::default();
    let a = objective("A");
    presented_plan(&states, &a, "# plan A");
    let mut gate = ScriptedGate::new([answer("discuss"), answer("split step 2")]);
    let effects = approve(&mut gate, &states, PlanEntry::ModelDuringAct, Some(&a));
    assert!(effects.queued.is_some());
    assert!(!effects.undecided());
}
