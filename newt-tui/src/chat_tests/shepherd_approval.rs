//! #3370: what the `shepherd` setting adds to plan approval. With the setting
//! off and no hint, approval is `plan_approval.rs`'s tests, unchanged:
//! `run_plan_approval` is `run_plan_approval_with(.., ShepherdAt::OFF)`.

use super::*;
use newt_core::agentic::{PlanEntry, PlanModeControl as _, PromptDisposition};
use newt_core::config::AtApproval;
use newt_core::Caveats;
use newt_policy::permissions::{
    ChoiceSpec, HumanQuestionOutcome, PermissionDecision, PermissionGate, PermissionRequest,
};

/// Answers the approval question with one scripted answer and records what
/// was asked and which answers were offered.
struct Gate {
    answer: &'static str,
    /// What is typed in the discussion field, when one opens.
    discussion: &'static str,
    asked: Vec<String>,
    offered: Vec<&'static str>,
}

impl Gate {
    fn answering(answer: &'static str) -> Self {
        Self {
            answer,
            discussion: answer,
            asked: Vec::new(),
            offered: Vec::new(),
        }
    }
}

impl PermissionGate for Gate {
    fn ask_dependency_fetch(&mut self, _: &Caveats, _: &PermissionRequest) -> PermissionDecision {
        PermissionDecision::Deny
    }
    fn ask(&mut self, _: &[PermissionRequest]) -> PermissionDecision {
        panic!("plan approval must never request a permission grant");
    }
    fn refresh_caveats(&mut self, _: &Caveats) -> PermissionDecision {
        panic!("plan approval must never re-mint caveats");
    }
    fn ask_question(&mut self, question: &str) -> HumanQuestionOutcome {
        self.asked.push(question.to_string());
        HumanQuestionOutcome::Answer(self.discussion.to_string())
    }
    fn ask_choice(&mut self, question: &str, options: &[ChoiceSpec]) -> HumanQuestionOutcome {
        self.offered = options.iter().map(|o| o.id).collect();
        self.asked.push(question.to_string());
        HumanQuestionOutcome::Answer(self.answer.to_string())
    }
}

fn objective() -> newt_core::TurnPromptContext {
    newt_core::TurnPromptContext::ephemeral_operator("conv-1", "split the file", "split the file")
}

fn approve(
    gate: &mut Gate,
    states: &ConversationModeStates,
    entry: PlanEntry,
    auto_approve: bool,
    shepherd: ShepherdAt,
) -> PlanApprovalEffects {
    let parent = objective();
    run_plan_approval_with(
        Some(gate),
        entry,
        &states.plan,
        &states.plan_draft,
        Some(&parent),
        PlanApprovalSeed {
            exit_guidance: "GUIDANCE",
            ledger_plan: Some("<plan>\n1. a\n2. b\n</plan>"),
        },
        auto_approve,
        shepherd,
        None,
        None,
    )
}

fn at(at: AtApproval) -> ShepherdAt {
    ShepherdAt { at, hint: false }
}

fn check_plan(steps: &[(newt_core::StepStatus, Option<&str>)]) -> newt_core::PlanSnapshot {
    newt_core::PlanSnapshot {
        steps: steps
            .iter()
            .map(|(status, verify)| newt_core::Step {
                verify: verify.map(str::to_string),
                ..newt_core::Step::new("a step", *status)
            })
            .collect(),
        ..Default::default()
    }
}

#[test]
fn publication_notice_names_main_steps_and_only_shows_member_checks() {
    use newt_core::StepStatus::{Active, Todo};
    let mut plan = check_plan(&[
        (Active, Some("cargo check")),
        (Todo, Some("gh pr list")),
        (Todo, None),
    ]);
    plan.steps[1].description = "Push branch, open PR".into();
    plan.steps[2].description = "Merge the PR when green".into();
    let (notice, guidance) = plan_check_notices(&plan, None, None, false, false);
    assert_eq!(notice, [
        "If members carry out this plan, the harness runs these acceptance commands, on the build lane and without network:",
        "  step-1: \"cargo check\"",
        "If members carry out this plan, the main session will do step-2 (Push branch, open PR); step-3 (Merge the PR when green) itself after the sub-agents finish.",
    ]);
    assert_eq!(guidance, None);
}

#[test]
fn all_publication_uses_ordinary_approved_implementation() {
    use newt_core::config::ShepherdSetting;
    use newt_core::StepStatus::{Active, Todo};
    let plan = check_plan(&[(Active, Some("git push")), (Todo, Some("gh pr create"))]);
    for setting in [ShepherdSetting::On, ShepherdSetting::Off] {
        // With a stopped run that landed part of the plan, the same plan is
        // the next test's subject.
        let states = ConversationModeStates::default();
        let mut gate = Gate::answering("yes");
        let shepherd = ShepherdAt::for_plan(setting, &plan, false, true);
        assert_eq!(shepherd.at, AtApproval::Implement);
        let effects = approve(
            &mut gate,
            &states,
            PlanEntry::ModelDuringAct,
            false,
            shepherd,
        );
        assert!(effects.shepherd.is_none(), "no member run is queued");
        assert!(!states.plan.is_plan_mode());
        let (_, origin) = effects
            .queued
            .expect("ordinary implementation")
            .into_input();
        assert!(implements_approved_plan(&origin));
    }
    let mut mixed = plan;
    mixed.steps[0].verify = Some("cargo check".into());
    assert_eq!(
        ShepherdAt::for_plan(ShepherdSetting::On, &mixed, false, true).at,
        AtApproval::Shepherd
    );
}

/// #3370, live: a run stopped after a step landed, and the plan approved next
/// had only publication left. Approved the ordinary way, the stopped run was
/// forgotten and the session had no worktree for what landed. It goes through
/// the run instead, exactly as a continuation with member steps does.
#[test]
fn publication_left_after_a_stopped_run_still_goes_through_the_run() {
    use newt_core::config::ShepherdSetting;
    use newt_core::StepStatus::{Active, Todo};
    let plan = check_plan(&[(Active, Some("git push")), (Todo, Some("gh pr create"))]);
    for setting in [ShepherdSetting::On, ShepherdSetting::Off] {
        assert_eq!(
            ShepherdAt::for_plan(setting, &plan, true, true).at,
            setting.continuing(),
            "{setting}"
        );
    }
    let states = ConversationModeStates::default();
    let mut gate = Gate::answering("yes");
    let shepherd = ShepherdAt::for_plan(ShepherdSetting::On, &plan, true, true);
    assert_eq!(shepherd.at, AtApproval::Shepherd);
    let effects = approve(
        &mut gate,
        &states,
        PlanEntry::ModelDuringAct,
        false,
        shepherd,
    );
    assert!(effects.shepherd.is_some(), "the run is queued");
}

#[test]
fn check_notice_all_checked_keeps_the_existing_text() {
    use newt_core::StepStatus::{Active, Todo};
    let plan = check_plan(&[(Active, Some("cargo check")), (Todo, Some("cargo test"))]);
    let (notice, guidance) = plan_check_notices(&plan, None, None, false, false);
    assert_eq!(notice, [
        "If members carry out this plan, the harness runs these acceptance commands, on the build lane and without network:",
        "  step-1: \"cargo check\"",
        "  step-2: \"cargo test\"",
    ]);
    assert_eq!(guidance, None);
}

#[test]
fn check_notice_some_unchecked_names_them_to_operator_and_planner() {
    use newt_core::StepStatus::{Active, Todo};
    let plan = check_plan(&[(Active, Some("cargo check")), (Todo, None)]);
    let (notice, guidance) = plan_check_notices(&plan, None, None, false, false);
    assert_eq!(notice[1], "  step-1: \"cargo check\"");
    assert_eq!(
        notice.last().unwrap(),
        "No acceptance command for step-2; only the reviewer will check these steps."
    );
    assert_eq!(guidance.as_deref(), Some(
        "Steps step-2 have no verify command and no default check; use update_plan with a verify command per step to fix this."
    ));
}

#[test]
fn check_notice_none_checked_still_warns() {
    use newt_core::StepStatus::{Active, Todo};
    let plan = check_plan(&[(Active, None), (Todo, None)]);
    let (notice, guidance) = plan_check_notices(&plan, None, None, false, false);
    assert_eq!(
        notice,
        ["No acceptance command for step-1, step-2; only the reviewer will check these steps."]
    );
    assert!(guidance
        .unwrap()
        .contains("Steps step-1, step-2 have no verify command"));
}

#[test]
fn resumed_plan_offers_and_dispatches_the_same_unfiltered_check() {
    use newt_core::agentic::shepherd::{approved_checks, split_open_steps};
    use newt_core::StepStatus::{Active, Done};

    let mut plan = check_plan(&[
        (Done, Some("old-check | tail -5")),
        (Active, Some("cargo check 2>&1 | tail -40")),
    ]);
    assert!(plan.prepare_verify_commands());
    assert!(!plan.prepare_verify_commands());
    assert_eq!(plan.steps[0].verify.as_deref(), Some("old-check | tail -5"));
    let (notice, guidance) = plan_check_notices(&plan, None, None, true, false);
    assert!(notice
        .iter()
        .any(|line| line.trim() == r#"step-2: "cargo check 2>&1""#));
    assert_eq!(guidance, None);
    let (members, _) = split_open_steps(&plan);
    assert_eq!(approved_checks(&members)["step-1"], "cargo check 2>&1");
}

#[test]
fn approval_flags_verify_commands_that_hide_failure_or_leave_the_worktree() {
    use newt_core::StepStatus::{Done, Todo};
    let plan = check_plan(&[
        (Done, Some("cd <worktree> && cargo test")),
        (Todo, Some("cargo check 2>&1 | tail -40")),
        (Todo, Some("cd <workspace> && cargo test")),
        (Todo, Some("printf '%s' '| head'")),
        (Todo, Some("cd crates/parser && cargo test")),
    ]);
    for shown in [true, false] {
        let (notice, guidance) = plan_check_notices(&plan, None, None, true, shown);
        let warnings = notice
            .iter()
            .filter(|line| line.starts_with("Check step-"))
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), 2, "{notice:?}");
        assert!(warnings[0].contains("step-2") && warnings[0].contains("exit status"));
        assert!(warnings[1].contains("step-3") && warnings[1].contains("worktree"));
        assert!(warnings[0].contains("\"| tail\""));
        assert!(warnings[1].contains("\"cd <workspace>\""));
        let advice = guidance.unwrap();
        assert!(advice.contains("update_plan"));
        assert!(warnings.iter().all(|line| advice.contains(line.as_str())));
    }
}

#[test]
fn check_notice_default_check_covers_missing_commands() {
    use newt_core::StepStatus::{Active, Todo};
    let plan = check_plan(&[(Active, Some("cargo check")), (Todo, None)]);
    let (notice, guidance) = plan_check_notices(&plan, Some("cargo test"), None, false, false);
    assert_eq!(
        notice.last().unwrap(),
        "Repository default for step-2: \"cargo test\""
    );
    assert_eq!(guidance, None);
    let plan = check_plan(&[(Active, None), (Todo, None)]);
    assert_eq!(
        plan_check_notices(&plan, Some("cargo test"), None, false, false),
        (
            vec!["Repository default for step-1, step-2: \"cargo test\"".into()],
            None
        )
    );
    let coder = newt_core::RoleProfile::parse("+++\n[gates]\npost = []\n+++\nCode.").unwrap();
    let (notice, guidance) =
        plan_check_notices(&plan, Some("cargo test"), Some(&coder), true, true);
    assert!(notice[0].starts_with("No acceptance command for step-1, step-2"));
    assert!(guidance.is_some());
}

#[test]
fn check_notice_labels_match_plan_numbers_even_after_done_steps() {
    use newt_core::StepStatus::{Active, Done, Todo};
    let plan = check_plan(&[(Done, None), (Active, Some("cargo check")), (Todo, None)]);
    let (notice, guidance) = plan_check_notices(&plan, None, None, false, false);
    assert_eq!(notice[1], "  step-2: \"cargo check\"");
    assert_eq!(
        notice.last().unwrap(),
        "No acceptance command for step-3; only the reviewer will check these steps."
    );
    assert!(guidance
        .unwrap()
        .contains("Steps step-3 have no verify command"));
    assert_eq!(
        plan_check_notices(&check_plan(&[(Done, None)]), None, None, false, false),
        (vec![], None)
    );
    assert_eq!(
        plan_check_notices(&check_plan(&[]), None, None, false, false),
        (vec![], None)
    );
}

#[test]
fn check_notice_build_approval_matches_the_grant_source() {
    use newt_core::StepStatus::{Active, Done, Todo};
    let roles = newt_core::agentic::shepherd::Roles::bundled();
    let mut coder_without_build = roles.coder.clone();
    coder_without_build.tools = Some(vec!["read_file".into()]);
    let build_notice =
        newt_core::agentic::shepherd::build_grant::approval_notice(&roles.coder, true, true)
            .unwrap();
    for (steps, default_check, has_approved_command) in [
        (
            vec![(Active, Some("cargo check")), (Todo, None)],
            None,
            true,
        ),
        (
            vec![(Done, Some("cargo test")), (Active, Some("cargo check"))],
            None,
            true,
        ),
        (
            vec![(Active, Some("cargo check")), (Todo, None)],
            Some("cargo test"),
            true,
        ),
        (vec![(Active, None), (Todo, None)], None, false),
        (
            vec![(Done, Some("cargo check")), (Active, None)],
            None,
            false,
        ),
        (vec![(Active, None)], Some("cargo check"), false),
        (vec![(Active, Some("  "))], None, false),
        (vec![], None, false),
    ] {
        let plan = check_plan(&steps);
        let original = plan_check_notices(&plan, default_check, None, false, false);
        for human in [true, false] {
            for (coder, allows_build) in [
                (Some(&roles.coder), true),
                (Some(&coder_without_build), false),
                (None, false),
            ] {
                let (notice, guidance) =
                    plan_check_notices(&plan, default_check, coder, human, false);
                let mut expected = original.0.clone();
                if has_approved_command && human && allows_build {
                    expected.push(build_notice.to_owned());
                }
                assert_eq!(
                    notice, expected,
                    "{steps:?} default={default_check:?} human={human}"
                );
                assert_eq!(guidance, original.1, "planner guidance must not change");
            }
        }
    }
}

/// `on`: a yes hands the steps to members. The planner's clamp is KEPT and
/// no implementing turn is queued, so the planner cannot start coding.
#[test]
fn on_keeps_the_clamp_and_queues_members_instead_of_an_implementing_turn() {
    for entry in [
        PlanEntry::ModelDuringAct,
        PlanEntry::IntakeInferred,
        PlanEntry::OperatorSelected,
    ] {
        let states = ConversationModeStates::default();
        let mut gate = Gate::answering("y");
        let effects = approve(&mut gate, &states, entry, false, at(AtApproval::Shepherd));
        assert_eq!(
            gate.asked,
            ["Approve this plan and hand its steps to members? [Y/n/discuss/abandon] "]
        );
        assert_eq!(gate.offered, ["yes", "no", "discuss", "abandon"]);
        assert!(effects.shepherd.is_some(), "{entry:?}");
        assert!(
            effects.queued.is_none(),
            "no implementing turn under {entry:?}"
        );
        assert!(states.plan.is_plan_mode(), "the planner stays clamped");
        assert!(
            !effects.switch_to_dev,
            "/mode dev waits for the members to finish"
        );
    }
}

#[test]
fn on_refused_or_discussed_starts_no_member() {
    for answer in ["n", "discuss"] {
        let states = ConversationModeStates::default();
        states.plan.set_plan_mode(true).unwrap();
        let mut gate = Gate::answering(answer);
        let effects = approve(
            &mut gate,
            &states,
            PlanEntry::ModelDuringAct,
            false,
            at(AtApproval::Shepherd),
        );
        assert!(effects.shepherd.is_none(), "{answer}");
        assert!(states.plan.is_plan_mode());
    }
}

/// #3648: under shepherding, `abandon` hands nothing to members and leaves
/// plan mode — the plan is dropped, not discussed.
#[test]
fn abandon_under_shepherding_hands_nothing_to_members_and_leaves_plan_mode() {
    for answer in ["abandon", "a"] {
        let states = ConversationModeStates::default();
        states.plan.set_plan_mode(true).unwrap();
        let mut gate = Gate::answering(answer);
        let effects = approve(
            &mut gate,
            &states,
            PlanEntry::ModelDuringAct,
            false,
            at(AtApproval::Shepherd),
        );
        assert!(
            effects.shepherd.is_none(),
            "{answer}: nothing may be handed to members"
        );
        assert!(
            !states.plan.is_plan_mode(),
            "{answer}: plan mode must be left"
        );
        assert!(effects.queued.is_none(), "{answer}: nothing may be queued");
    }
}

fn two_step_plan() -> newt_core::PlanSnapshot {
    use newt_core::StepStatus::{Active, Todo};
    check_plan(&[(Active, None), (Todo, None)])
}

const PLAIN_QUESTION: &str = "Approve this plan? [Y/n/discuss/abandon] ";

/// Invariant 4: while shepherding is off, the question for a plan that
/// shepherding would hand to members carries the hint, and the answers and
/// their meanings are the plain ones: a yes implements in this context.
#[test]
fn off_puts_the_hint_inside_the_question_for_a_plan_of_several_steps() {
    use newt_core::config::ShepherdSetting;
    let shepherd = ShepherdAt::for_plan(ShepherdSetting::Off, &two_step_plan(), false, true);
    assert_eq!(shepherd.at, AtApproval::Implement);
    let states = ConversationModeStates::default();
    states.plan.set_plan_mode(true).unwrap();
    let mut gate = Gate::answering("y");
    let effects = approve(
        &mut gate,
        &states,
        PlanEntry::IntakeInferred,
        false,
        shepherd,
    );
    assert_eq!(
        gate.asked,
        [format!(
            "Shepherding lets newt manage a flock of sub-agents, in workflows it scripts. \
             You approve each workflow before it runs.\n{PLAIN_QUESTION}"
        )]
    );
    assert_eq!(gate.offered, ["yes", "no", "discuss", "abandon"]);
    assert!(effects.shepherd.is_none());
    assert!(
        !states.plan.is_plan_mode(),
        "a yes lifts the clamp as before"
    );
    let (_, origin) = effects.queued.expect("the implementing turn").into_input();
    assert!(implements_approved_plan(&origin));
}

/// Invariant 4: a one-step plan has nothing to hand out, so no hint; nor
/// while shepherding is on, which needs none.
#[test]
fn no_hint_for_a_one_step_plan_or_while_shepherding_is_on() {
    use newt_core::config::ShepherdSetting;
    use newt_core::StepStatus::Todo;
    let one_step = check_plan(&[(Todo, None)]);
    assert!(!ShepherdAt::for_plan(ShepherdSetting::Off, &one_step, false, true).hint);
    assert!(!ShepherdAt::for_plan(ShepherdSetting::On, &two_step_plan(), false, true).hint);
    let states = ConversationModeStates::default();
    let mut gate = Gate::answering("y");
    approve(
        &mut gate,
        &states,
        PlanEntry::IntakeInferred,
        false,
        ShepherdAt::for_plan(ShepherdSetting::Off, &one_step, false, true),
    );
    assert_eq!(gate.asked, [PLAIN_QUESTION]);
}

/// Invariant 4, as restated after review: while off, the question carries the
/// hint exactly when switching to on would shepherd this plan, by the routing
/// on itself uses. Steps that all belong to the main session get none; the
/// rest of a plan a stopped run landed part of gets one, however short; a
/// session with no member host gets none.
#[test]
fn the_hint_shows_exactly_when_on_would_shepherd_the_plan() {
    use newt_core::config::ShepherdSetting::{Off, On};
    use newt_core::StepStatus::{Active, Todo};
    let main_only = check_plan(&[(Active, Some("git push")), (Todo, Some("gh pr create"))]);
    let one_step = check_plan(&[(Todo, None)]);
    let cases = [
        (&main_only, false, true, false),
        (&one_step, true, true, true),
        (&main_only, true, true, true),
        (&two_step_plan(), false, true, true),
        (&two_step_plan(), false, false, false),
        (&one_step, true, false, false),
    ];
    for (plan, landed, host, hinted) in cases {
        let off = ShepherdAt::for_plan(Off, plan, landed, host);
        let on = ShepherdAt::for_plan(On, plan, landed, host);
        assert_eq!(off.hint, hinted, "{landed} {host} {plan:?}");
        assert_eq!(off.hint, on.at == AtApproval::Shepherd, "{landed} {host}");
        assert_eq!(off.at, AtApproval::Implement);
        assert!(!on.hint);
    }
}

/// Invariant 4, after review: `/flock shepherd on` typed in the discussion field
/// is not feedback for the planner. It comes back as the setting to apply, the
/// clamp stays, no turn is queued, and the same plan awaits its question again.
#[test]
fn shepherding_on_in_the_discussion_field_asks_again_instead_of_queuing_a_turn() {
    use newt_core::config::ShepherdSetting;
    let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
    newt_core::process_env::remove_var(newt_core::config::SHEPHERD_ENV);
    let plan = two_step_plan();
    let states = ConversationModeStates::default();
    states.plan.set_plan_mode(true).unwrap();
    let mut gate = Gate {
        discussion: "/flock shepherd on",
        ..Gate::answering("discuss")
    };
    let effects = approve(
        &mut gate,
        &states,
        PlanEntry::IntakeInferred,
        false,
        ShepherdAt::for_plan(ShepherdSetting::Off, &plan, false, true),
    );
    assert_eq!(
        gate.asked.last().unwrap(),
        crate::permissions::PLAN_DISCUSS_QUESTION
    );
    assert_eq!(crate::settings_form::shepherding(), ShepherdSetting::On);
    assert!(effects.shepherding.is_some(), "the loop asks again");
    assert!(
        effects.queued.is_none(),
        "the command never reaches the planner"
    );
    assert!(effects.shepherd.is_none());
    assert!(states.plan.is_plan_mode(), "discuss keeps the clamp");
}

/// #3370 final review: the discussion field read `/flock shepherd` with its own
/// parser, which wanted a literal space. `/flock shepherd<TAB>on` set on at the
/// chat prompt but cancelled the field. Both now use the dispatcher's parser:
/// the tab sets on in both, and a bad argument in the field is refused with
/// the dispatcher's usage text, writes nothing and prints no receipt.
#[test]
fn the_discussion_field_parses_shepherding_as_the_dispatcher_does() {
    use crate::permissions::{apply_chat_prompt_policy, free_text_form, PLAN_DISCUSS_QUESTION};
    use newt_core::config::{ShepherdSetting, SHEPHERD_ENV};
    use newt_core::interaction_surface::SurfaceInteraction;
    let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
    let discuss = |line: &'static str| {
        let field = SurfaceInteraction::blocking(free_text_form(PLAN_DISCUSS_QUESTION));
        let typed = HumanQuestionOutcome::Answer(line.into());
        assert_eq!(
            apply_chat_prompt_policy(&field, typed.clone()),
            (typed, None)
        );
        let states = ConversationModeStates::default();
        states.plan.set_plan_mode(true).unwrap();
        let mut gate = Gate {
            discussion: line,
            ..Gate::answering("discuss")
        };
        let effects = approve(
            &mut gate,
            &states,
            PlanEntry::IntakeInferred,
            false,
            ShepherdAt::for_plan(ShepherdSetting::Off, &two_step_plan(), false, true),
        );
        assert!(effects.queued.is_none(), "{line} never reaches the planner");
        effects.shepherding.expect("the command ran")
    };
    let tabbed = "/flock\tshepherd\ton";

    newt_core::process_env::remove_var(SHEPHERD_ENV);
    crate::dispatch_slash(tabbed, ".", false, false, false).unwrap();
    assert_eq!(crate::settings_form::shepherding(), ShepherdSetting::On);

    newt_core::process_env::remove_var(SHEPHERD_ENV);
    let receipt = discuss(tabbed);
    assert_eq!(crate::settings_form::shepherding(), ShepherdSetting::On);
    assert!(!receipt.starts_with("usage:"), "{receipt}");

    newt_core::process_env::remove_var(SHEPHERD_ENV);
    let refused = discuss("/flock shepherd maybe");
    assert_eq!(
        refused,
        crate::commands::settings::shepherding_command("/flock shepherd maybe")
    );
    assert!(refused.starts_with("usage: /flock shepherd"), "{refused}");
    assert!(std::env::var(SHEPHERD_ENV).is_err(), "nothing written");
}

/// An automatic approval hands a plan to members only under `on`, because
/// `on` and `/mode full-auto` are both the operator's standing choice.
#[test]
fn automatic_approval_starts_members_under_on_and_never_under_off() {
    use newt_core::config::ShepherdSetting;
    let states = ConversationModeStates::default();
    states.plan.set_plan_mode(true).unwrap();
    let mut gate = Gate::answering("unused");
    let effects = approve(
        &mut gate,
        &states,
        PlanEntry::ModelDuringAct,
        true,
        ShepherdAt::for_plan(ShepherdSetting::Off, &two_step_plan(), false, true),
    );
    assert!(gate.asked.is_empty());
    assert!(effects.shepherd.is_none());
    assert!(effects.queued.is_some());

    let states = ConversationModeStates::default();
    let effects = approve(
        &mut gate,
        &states,
        PlanEntry::ModelDuringAct,
        true,
        at(AtApproval::Shepherd),
    );
    assert!(gate.asked.is_empty());
    assert!(effects.shepherd.is_some());
    assert!(effects.notice.contains("auto-approved"));
}

/// The planner cannot write while a shepherded plan runs: the one turn it is
/// handed is a Plan-disposition turn whatever its text resembles, and it is
/// never marked as the implementing turn of an approved plan.
#[test]
fn a_shepherd_return_is_a_plan_turn_and_never_an_implementing_one() {
    let turn = PendingPlanTurn {
        text: format!(
            "{} Members carried out every step. implement it now and fix the build",
            newt_core::agentic::PLAN_APPROVAL_PREFIX
        ),
        parent: Box::new(objective()),
        kind: PlanTurnKind::ShepherdReturn,
    };
    let (input, origin) = turn.into_input();
    let ReadOutcome::Line(text) = input else {
        panic!("a line of input")
    };
    assert!(
        !origin.is_operator(),
        "harness text is never operator input"
    );
    assert!(matches!(
        origin,
        ModelInputOrigin::HarnessPlanApproval {
            turn: HarnessPlanTurn::PlannerReturn,
            ..
        }
    ));
    let lexicon = newt_core::agentic::DispositionLexicon::default();
    let intake = intake_for_accepted_prompt(
        &origin,
        &text,
        None,
        &RecordedDispositions::default(),
        &lexicon,
    );
    assert_eq!(intake.disposition(), PromptDisposition::Plan);
    assert_eq!(intake.manifest().pending_decision_count(), 0);

    // The real text of a stopped run names two things the planner may do. A
    // live run showed that sentence to the operator as a decision to lock.
    let stopped = format!(
        "{} Your plan was approved, and separate coder and reviewer agents carried it out \
         until one step stopped. Do not change files. Read what you need, then do one of two \
         things: revise the remaining steps with update_plan, or tell the operator what has \
         to be decided.",
        newt_core::agentic::PLAN_APPROVAL_PREFIX
    );
    assert_eq!(
        newt_core::agentic::PromptIntake::analyze_with(&stopped, &lexicon).disposition(),
        PromptDisposition::Ask,
        "control: read as an operator prompt, this text asks for a decision"
    );
    let intake = intake_for_accepted_prompt(
        &origin,
        &stopped,
        None,
        &RecordedDispositions::default(),
        &lexicon,
    );
    assert_eq!(intake.disposition(), PromptDisposition::Plan);
    assert_eq!(intake.manifest().pending_decision_count(), 0);
    // Control: the same words as the ordinary approval seed are an Act turn.
    assert_eq!(
        plan_approval_intake(&text, &lexicon).disposition(),
        PromptDisposition::Act
    );
}

/// #3370: a run that landed every step hands the main session one turn, after
/// the clamp lifts, and it is an acting turn, not the planner's read-only one.
#[test]
fn a_finished_run_hands_the_main_session_one_acting_turn() {
    let states = ConversationModeStates::default();
    states.plan.set_plan_mode(true).unwrap();
    let mut remaining = check_plan(&[
        (newt_core::StepStatus::Active, Some("git push")),
        (newt_core::StepStatus::Todo, Some("gh pr create")),
    ]);
    remaining.steps[0].description = "Push the branch".into();
    remaining.steps[1].description = "Open a PR".into();
    let text =
        newt_core::agentic::shepherd::finished_turn(2, "shepherd/all", Some("/wt"), &remaining);

    let turn = finish_run(&states, Some(text.clone()), Box::new(objective()))
        .expect("one turn is pending for the main session");
    assert!(!states.plan.is_plan_mode(), "the clamp lifts first");
    assert!(states.stopped_run().is_none());

    let (input, origin) = turn.into_input();
    let ReadOutcome::Line(line) = input else {
        panic!("a line of input")
    };
    assert_eq!(line, text);
    assert!(!origin.is_operator());
    assert!(matches!(
        origin,
        ModelInputOrigin::HarnessPlanApproval {
            turn: HarnessPlanTurn::RunFinished,
            ..
        }
    ));
    let intake = intake_for_accepted_prompt(
        &origin,
        &line,
        None,
        &RecordedDispositions::default(),
        &newt_core::agentic::DispositionLexicon::default(),
    );
    assert_eq!(intake.disposition(), PromptDisposition::Act);
    assert_eq!(intake.manifest().pending_decision_count(), 0);

    // A run with nothing to say still lifts the clamp and queues nothing.
    states.plan.set_plan_mode(true).unwrap();
    assert!(finish_run(&states, None, Box::new(objective())).is_none());
    assert!(!states.plan.is_plan_mode());
}

/// #3370: the operator approved the plan that just finished, not the next
/// one. Only the approval-seeded implementing turn carries that decision, so a
/// new multi-step plan recorded during the finished-run turn (a fix after a red
/// check, say) is put to the operator like any other.
#[test]
fn only_the_approval_seeded_turn_is_an_implementing_approved_one() {
    let turn = |kind| PendingPlanTurn {
        text: "t".to_string(),
        parent: Box::new(objective()),
        kind,
    };
    let implementing = |kind| implements_approved_plan(&turn(kind).into_input().1);
    assert!(implementing(PlanTurnKind::Approval), "control");
    assert!(!implementing(PlanTurnKind::ShepherdReturn));
    assert!(!implementing(PlanTurnKind::ShepherdFinished));

    let states = ConversationModeStates::default();
    let finished = finish_run(&states, Some("t".to_string()), Box::new(objective())).unwrap();
    let (_, origin) = finished.into_input();
    states
        .plan
        .set_implementing_approved(implements_approved_plan(&origin));
    assert!(
        !states.plan.implementing_approved_plan(),
        "a plan recorded in the finished-run turn must still be asked about"
    );
}

#[test]
fn a_shown_checklist_names_the_commands_so_the_notice_does_not_repeat_them() {
    use newt_core::StepStatus::{Active, Todo};
    let plan = check_plan(&[(Active, Some("cargo check")), (Todo, Some("cargo test"))]);
    let (notice, guidance) = plan_check_notices(&plan, None, None, false, true);
    assert_eq!(notice, [
        "If members carry out this plan, the harness runs each step's verify command, on the build lane and without network.",
    ]);
    assert_eq!(guidance, None);
}

/// #3486: TDD is the default. A plan whose member steps include no failing
/// test first is flagged at approval; one with a tdd-red step, or with only
/// main-session steps, is not.
#[test]
fn a_plan_with_no_failing_test_first_is_flagged() {
    use newt_core::StepStatus::{Active, Todo};
    let mut plan = check_plan(&[(Active, Some("cargo check")), (Todo, Some("cargo test"))]);
    let flagged = tdd_notice(&plan, None).expect("no red step");
    assert!(flagged.contains("tdd-red"), "{flagged}");
    plan.steps[0].role = Some("tdd-red".into());
    plan.steps[1].role = Some("tdd-green".into());
    assert_eq!(tdd_notice(&plan, None), None);
    let publication = check_plan(&[(Active, Some("git push")), (Todo, Some("gh pr create"))]);
    assert_eq!(tdd_notice(&publication, None), None);
}

/// Codex review of #3487: a red or green step with no verify command of its
/// own will not run, default check or not, and approval says so.
#[test]
fn a_red_step_with_no_check_is_named_at_approval() {
    use newt_core::StepStatus::{Active, Todo};
    let mut plan = check_plan(&[(Active, None), (Todo, None)]);
    plan.steps[0].role = Some("tdd-red".into());
    let (notice, _) = plan_check_notices(&plan, Some("cargo check"), None, false, false);
    let text = notice.join("\n");
    assert!(
        text.contains("red or green step step-1: it will not run"),
        "{text}"
    );
    assert!(text.contains("Repository default for step-2"), "{text}");
}

#[test]
fn investigation_approval_names_the_report_and_omits_the_default_build() {
    let mut plan = check_plan(&[(newt_core::StepStatus::Active, None)]);
    plan.steps[0].description = "Inspect the failing job".into();
    for role in [None, Some("investigate".to_owned())] {
        plan.steps[0].role = role;
        let (notice, guidance) = plan_check_notices(&plan, Some("cargo test"), None, true, false);
        assert!(notice
            .iter()
            .any(|line| line.contains("review the findings")));
        assert!(!notice.iter().any(|line| line.contains("cargo test")));
        assert_eq!(guidance, None);
        assert_eq!(tdd_notice(&plan, None), None);
    }
}

/// #3834. A single scoped job needs an isolated worker. The approval names
/// both the exact project check and the file, even on a single-step plan.
#[test]
fn assigned_plan_approval_shows_files_and_the_host_check() {
    use newt_core::config::ShepherdSetting;
    let plan:newt_core::PlanSnapshot=serde_json::from_value(serde_json::json!({
        "target_paths":["src/parser.rs"],
        "steps":[{"description":"Trim whitespace","status":"Active","verify":"cargo test --test parser"}]
    })).unwrap();
    assert_eq!(
        ShepherdAt::for_plan(ShepherdSetting::On, &plan, false, true).at,
        AtApproval::Shepherd
    );
    let roles = newt_core::agentic::shepherd::Roles::bundled();
    let (notice, _) = plan_check_notices(&plan, None, Some(&roles.coder), true, false);
    let notice = notice.join("\n");
    assert!(notice.contains("src/parser.rs"), "{notice}");
    assert!(notice.contains("cargo test --test parser"), "{notice}");
    assert!(!notice.contains("Coders may also"), "{notice}");
    let states = ConversationModeStates::default();
    let parent = objective();
    let mut gate = Gate::answering("n");
    let effects = run_plan_approval_with(
        Some(&mut gate),
        PlanEntry::ModelDuringAct,
        &states.plan,
        &states.plan_draft,
        Some(&parent),
        PlanApprovalSeed {
            exit_guidance: "",
            ledger_plan: None,
        },
        false,
        at(AtApproval::Shepherd),
        Some(&(plan, Vec::new())),
        None,
    );
    assert!(effects.shepherd.is_none() && effects.queued.is_none());
    assert!(gate.asked[0].contains("src/parser.rs"));
    assert!(gate.asked[0].contains("cargo test --test parser"));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:56 EST | Date: 2026-12-25
