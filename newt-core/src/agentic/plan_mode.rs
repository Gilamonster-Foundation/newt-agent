//! Session-local control for the model-entered Plan phase.
//!
//! Core owns the `enter_plan_mode` / `exit_plan_mode` tools, but the embedding
//! session owns their state. Keeping that state behind an injected collaborator
//! prevents one TUI session (or one concurrent test) from changing another.

/// Session-local state behind `enter_plan_mode` and `exit_plan_mode`.
///
/// Entering Plan can only attenuate the active turn. The dispatcher consults
/// [`Self::is_plan_mode`] before every tool call, so a successful enter takes
/// effect immediately for later calls in the same model tool round.
pub trait PlanModeControl: Send + Sync {
    /// Whether the model-entered Plan phase is currently active.
    fn is_plan_mode(&self) -> bool;

    /// Enter or leave the model-entered Plan phase.
    ///
    /// Implementations should update only state owned by the current session.
    fn set_plan_mode(&self, active: bool) -> Result<(), String>;

    /// #2424: the model called `exit_plan_mode` this round, asking for the
    /// clamp to be lifted. Does NOT lift it — recorded separately from
    /// [`Self::is_plan_mode`] so calls made between the request and the
    /// turn's end still see the clamp. Only the turn-end approval hook may
    /// actually call `set_plan_mode(false)`.
    fn request_exit(&self) -> Result<(), String>;

    /// Whether an approval request is pending, without consuming it.
    ///
    /// Provider loops use this after recording a tool batch to yield to the
    /// caller's approval hook. The clamp and request stay intact until that
    /// hook handles the operator's answer. Legacy embedders that do not expose
    /// this query retain their existing turn-end handoff behavior.
    fn exit_requested(&self) -> bool {
        false
    }

    /// Take-and-clear whether [`Self::request_exit`] was called since the
    /// last take. The turn-end hook calls this once, at most, per turn.
    fn take_exit_requested(&self) -> bool;

    /// Whether the current turn is the implementing turn an approval
    /// seeded. The executor's plan-before-act arm does not ask about a plan
    /// the operator just approved when the model records it in the ledger.
    /// Embedders that never seed such a turn keep the default.
    fn implementing_approved_plan(&self) -> bool {
        false
    }

    /// #3440: the session's `shepherd` setting, for the model's
    /// `shepherd_mode` tool. `None` where the embedder has no such setting.
    fn shepherd(&self) -> Option<crate::config::ShepherdSetting> {
        None
    }

    /// Change the session's `shepherd` setting. Called only once the operator
    /// has said yes to the change. Implementations write what `/flock
    /// shepherd` writes, through the same recorder, so the change is
    /// journalled like one the operator typed, with `shepherd_mode` as its
    /// route.
    fn set_shepherd(&self, _to: crate::config::ShepherdSetting) -> Result<(), String> {
        Err("this session has no shepherd setting".to_string())
    }

    /// Whether the operator already declined a change to this value during
    /// the current turn. One no settles the value until the turn ends.
    fn shepherd_declined(&self, _to: crate::config::ShepherdSetting) -> bool {
        false
    }

    /// The operator declined a change to this value. Remembered until the
    /// turn ends.
    fn decline_shepherd(&self, _to: crate::config::ShepherdSetting) {}
}

/// One revision of the model's in-progress Plan-phase draft.
///
/// design: `docs/design/plan-mode-draft-present-approve.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanDraft {
    /// Monotonic per-session revision number, starting at 1.
    pub revision: u32,
    /// The composed Markdown `render_report` would otherwise have displayed.
    pub markdown: String,
}

/// The exact draft the operator was shown, identified by its content — the
/// snapshot an approval binds to. Approval seeds implementation from THIS,
/// never from whatever the mutable draft slot holds later, so a draft saved
/// after presentation (or under another objective) cannot ride an earlier
/// "yes". The id is `RawContentId` over the Markdown bytes (a `PlanDraft` is
/// an opaque byte payload here, not a structured record).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentedPlan {
    pub draft: PlanDraft,
    pub id: content_addressable::RawContentId,
}

impl PresentedPlan {
    pub fn new(draft: PlanDraft) -> Self {
        let id = content_addressable::RawContentId::from_content(draft.markdown.as_bytes());
        Self { draft, id }
    }
}

/// Session-local sink for the model's in-progress Plan-phase draft.
///
/// Under the Plan disposition, `render_report` replaces this draft instead of
/// printing it — one draft slot, not a growing transcript of near-identical
/// displays. Implementations own where the draft is persisted (e.g. the
/// session's `plan.md`); newt-core gains no filesystem authority from this
/// trait, and the model's own clamp is untouched because the harness does the
/// write.
pub trait PlanDraftSink: Send + Sync {
    /// Replace the draft with `markdown`. Returns the new revision number
    /// (the prior revision plus one; the first save is revision 1).
    fn save_draft(&self, markdown: String) -> Result<u32, String>;

    /// The latest saved draft this session, if any `render_report` call has
    /// landed one yet. Used to present exactly once at the end of a planning
    /// turn — never polled mid-turn to decide model-facing behavior.
    fn latest_draft(&self) -> Option<PlanDraft>;
}

/// How the model-entered Plan phase now clamping the turn was reached.
/// Decides what an approval may do (design:
/// `docs/design/plan-mode-draft-present-approve.md`, #2424) — the caveats a
/// turn started with are the ceiling an approval inside it may restore, never
/// widen past.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanEntry {
    /// The model called `enter_plan_mode` inside an already-validated Act
    /// turn. The turn's own Act disposition was checked at turn start; the
    /// Plan clamp is a LOCAL, later-arriving restriction on top of it.
    /// Approval can simply lift the local clamp and let the same turn
    /// continue — it restores authority the turn already held, mints none.
    ModelDuringAct,
    /// Intake resolved this turn as Plan from the start (the observed bug
    /// case): the turn's own caveats were met with `plan_phase_clamp()` at
    /// turn start, so there is no wider Act disposition to fall back into.
    /// Approval must end this turn and seed a fresh Act turn with the
    /// approved plan — lifting the clamp mid-turn here would mint authority
    /// the turn was never validated for.
    IntakeInferred,
    /// The operator explicitly set `/mode plan`. Approval offers switching
    /// to `/mode dev` as the operator's own act, then proceeds exactly like
    /// [`Self::IntakeInferred`].
    OperatorSelected,
}

impl PlanEntry {
    /// Whether an approval may resume the SAME turn (true only when that
    /// turn's own disposition was already Act — see [`Self::ModelDuringAct`]).
    #[must_use]
    pub fn resumes_same_turn(self) -> bool {
        matches!(self, Self::ModelDuringAct)
    }
}

/// What an approval question resolved to. Never mints authority — see
/// [`PlanEntry`]'s own doc for why the two variants differ in scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanVerdict {
    /// Approved. [`PlanEntry::resumes_same_turn`] on the entry that produced
    /// this verdict says whether the caller may continue the current turn or
    /// must end it and seed a fresh Act turn with the approved plan.
    Approved,
    /// Stay clamped read-only. `feedback`, when present, is the operator's
    /// own text (a rejection reason, a "discuss" follow-up, or anything
    /// else typed instead of an unambiguous yes/no) — fed back as the next
    /// operator prompt. `None` means a plain no, or no operator answer was
    /// obtained at all (unavailable/cancelled/exit/closed/failed all fail
    /// closed to this, per [`HumanQuestionOutcome`]'s own variants).
    StayClamped { feedback: Option<String> },
    /// #3648: the operator dropped the plan instead of approving or staying.
    /// Leave plan mode, clear the draft so nothing is presented or seeded
    /// later, queue no turn, and hand nothing to members. For
    /// [`PlanEntry::OperatorSelected`] this also requests a switch back to
    /// [`crate::operating_mode::OperatingMode::Chat`], since `/mode plan`
    /// was the operator's own standing choice.
    Abandoned,
}

/// The answers a plan question offers, in presentation order. `yes`
/// is the default for a blank submission (`[Y/n/discuss/abandon]`).
/// Cancellation or unavailable input is not a submission and never approves.
/// `discuss` opens a free-text follow-up whose text is fed back to the model.
/// `abandon` (#3648) drops the plan and returns to chat.
pub const PLAN_APPROVAL_CHOICES: &[newt_policy::permissions::ChoiceSpec] = &[
    newt_policy::permissions::ChoiceSpec {
        id: "yes",
        label: "yes — implement this plan",
        key: "y",
        role: newt_interaction::SemanticRole::Allow,
    },
    newt_policy::permissions::ChoiceSpec {
        id: "no",
        label: "no — stay in plan mode",
        key: "n",
        role: newt_interaction::SemanticRole::Deny,
    },
    newt_policy::permissions::ChoiceSpec {
        id: "discuss",
        label: "discuss — tell the model what to change",
        key: "d",
        role: newt_interaction::SemanticRole::Value,
    },
    newt_policy::permissions::ChoiceSpec {
        id: "abandon",
        label: "abandon — drop this plan and return to chat",
        key: "a",
        role: newt_interaction::SemanticRole::Deny,
    },
];

/// Map a submitted answer to approval, decline, abandon or verbatim feedback.
/// Blank, `y`/`yes`, and bare continuation answers approve; `n`/`no` declines;
/// `abandon`/`a` (#3648) drops the plan. Non-answer outcomes always retain the
/// clamp, regardless of the default.
#[must_use]
pub fn plan_verdict(
    _entry: PlanEntry,
    outcome: newt_policy::permissions::HumanQuestionOutcome,
) -> PlanVerdict {
    use newt_policy::permissions::HumanQuestionOutcome;
    let HumanQuestionOutcome::Answer(text) = outcome else {
        // Unavailable, Cancelled, ExitRequested, InputClosed, InputFailed —
        // none of them carry an answer, so none of them can approve.
        return PlanVerdict::StayClamped { feedback: None };
    };
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("y")
        || trimmed.eq_ignore_ascii_case("yes")
    {
        return PlanVerdict::Approved;
    }
    // "go", "do it", "proceed", "ship it": the operator's natural yes at a
    // plan question. The one continuation table decides what counts.
    if crate::classifiers::is_bare_continuation(trimmed) {
        return PlanVerdict::Approved;
    }
    if trimmed.eq_ignore_ascii_case("n") || trimmed.eq_ignore_ascii_case("no") {
        return PlanVerdict::StayClamped { feedback: None };
    }
    // #3648: the fourth offered answer. Checked after yes/no so the existing
    // mappings are untouched; `a` is not a bare continuation.
    if trimmed.eq_ignore_ascii_case("abandon") || trimmed.eq_ignore_ascii_case("a") {
        return PlanVerdict::Abandoned;
    }
    PlanVerdict::StayClamped {
        feedback: Some(text),
    }
}

/// `no` first: a blank submission selects the first choice, and the model
/// proposed this change, so the default declines it.
const SHEPHERD_CHANGE_CHOICES: &[newt_policy::permissions::ChoiceSpec] = &[
    newt_policy::permissions::ChoiceSpec {
        id: "no",
        label: "no — leave shepherd mode as it is",
        key: "n",
        role: newt_interaction::SemanticRole::Deny,
    },
    newt_policy::permissions::ChoiceSpec {
        id: "yes",
        label: "yes — change it",
        key: "y",
        role: newt_interaction::SemanticRole::Allow,
    },
];

/// #3440: `shepherd_mode` reads the session's `shepherd` setting and asks the
/// operator to change it. Asked "can you turn shepherd mode on?", a model with
/// no such tool answered that the mode did not exist.
pub(crate) fn shepherd_mode_tool_definition() -> serde_json::Value {
    use crate::config::ShepherdSetting;
    let values = ShepherdSetting::ALL.map(ShepherdSetting::as_str);
    let meanings = ShepherdSetting::ALL.map(|s| format!("{s}: {}", s.describe()));
    serde_json::json!({
        "type": "function",
        "function": {
            "name": "shepherd_mode",
            "description": "Read or change shepherd mode: whether sub-agents (a coder and a \
                            reviewer, called members) carry out the steps of a plan the operator \
                            approves while you stay the planner. No arguments reads the setting. \
                            `set` asks the operator to change it for this session; nothing changes \
                            unless they say yes.",
            "parameters": {
                "type": "object",
                "properties": {
                    "set": {
                        "type": "string",
                        "enum": values,
                        "description": format!("{}.", meanings.join(". "))
                    }
                },
                "required": []
            }
        }
    })
}

/// Read the session's `shepherd` setting, or ask the operator to change it.
/// The model proposes and the operator decides: no answer but their own yes
/// moves the setting, so what a later plan approval does is never something
/// the model chose alone.
pub(crate) fn execute_shepherd_mode(
    args: &serde_json::Value,
    control: &dyn PlanModeControl,
    gate: Option<&mut dyn newt_policy::permissions::PermissionGate>,
) -> String {
    use crate::config::ShepherdSetting;
    use newt_policy::permissions::HumanQuestionOutcome;
    let Some(now) = control.shepherd() else {
        return "shepherd mode is not available in this session.".to_string();
    };
    let said =
        |lead: &str, setting: ShepherdSetting| format!("{lead} {setting}: {}.", setting.describe());
    // A small model fills an optional argument with "" as often as it omits it.
    let given =
        |value: &&serde_json::Value| !value.is_null() && value.as_str().map(str::trim) != Some("");
    let Some(asked) = args.get("set").filter(given) else {
        return said("shepherd mode is", now);
    };
    let still =
        |problem: &str, next: &str| format!("{problem}; shepherd mode is still {now}.{next}");
    let Some(want) = asked.as_str().and_then(|text| {
        ShepherdSetting::ALL
            .into_iter()
            .find(|s| s.as_str().eq_ignore_ascii_case(text.trim()))
    }) else {
        let values = ShepherdSetting::ALL.map(ShepherdSetting::as_str).join(", ");
        return still(&format!("shepherd_mode: `set` must be one of {values}"), "");
    };
    if want == now {
        return said("shepherd mode is already", now);
    }
    // A change that did not happen for want of the operator's yes ends with
    // their own command. In live runs a model that did not ask again passed
    // it on only when the result had named it, and a sentence telling it to
    // call again changed nothing (#3440).
    let lever = format!(" They can run /flock shepherd {want}.");
    // One no to a value settles it for the turn: a model that asks again, in
    // any spelling, does not put the question back in front of the operator.
    if control.shepherd_declined(want) {
        let problem = format!(
            "the operator already declined a change to {want} in this turn and is not asked again"
        );
        return still(&problem, &lever);
    }
    // `on` outlasts the plan that prompted it. Under full-auto this yes is the
    // only one behind every later hand-off, and no person approves a step's
    // acceptance command, so the executor forwards one only where the
    // session's exec scope already permits it.
    let standing = if want == ShepherdSetting::On {
        "\nIt stays on for this session. Under /mode full-auto those plans go to members without \
         asking you, and acceptance commands you have not already allowed are not run."
    } else {
        ""
    };
    let answer = gate.map(|gate| {
        gate.ask_choice(
            &format!(
                "{agent} asks to set this session's shepherd mode to {want} (now {now}).\n{want}: {}{standing}",
                want.describe(), agent = crate::build_info::agent_name()
            ),
            SHEPHERD_CHANGE_CHOICES,
        )
    });
    match answer {
        Some(HumanQuestionOutcome::Answer(text))
            if ["y", "yes"].contains(&text.trim().to_ascii_lowercase().as_str()) =>
        {
            match control.set_shepherd(want) {
                Ok(()) => said("the operator agreed; shepherd mode is now", want),
                Err(error) => still(&format!("shepherd_mode: {error}"), ""),
            }
        }
        // Esc and Ctrl-C are the operator's own no, not an absent operator.
        Some(
            HumanQuestionOutcome::Answer(_)
            | HumanQuestionOutcome::Cancelled
            | HumanQuestionOutcome::ExitRequested,
        ) => {
            control.decline_shepherd(want);
            still("the operator declined", &lever)
        }
        _ => still("shepherd_mode: the operator could not be asked", &lever),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use newt_policy::permissions::HumanQuestionOutcome;

    /// The operator-selected default approves an actually submitted blank;
    /// missing input remains a separate, non-answer outcome.
    #[test]
    fn plan_default_yes_blank_submission_approves() {
        for entry in [
            PlanEntry::IntakeInferred,
            PlanEntry::ModelDuringAct,
            PlanEntry::OperatorSelected,
        ] {
            for text in ["", "   ", "\t\n"] {
                assert_eq!(
                    plan_verdict(entry, HumanQuestionOutcome::Answer(text.into())),
                    PlanVerdict::Approved
                );
            }
        }
    }

    /// Selection UIs select the first offered answer when Enter is pressed.
    #[test]
    fn plan_default_yes_is_the_first_choice() {
        assert_eq!(
            PLAN_APPROVAL_CHOICES
                .iter()
                .map(|choice| choice.id)
                .collect::<Vec<_>>(),
            ["yes", "no", "discuss", "abandon"]
        );
    }

    #[test]
    fn yes_approves_case_insensitively_and_trimmed() {
        for text in ["y", "Y", "yes", "YES", "  y  ", "Yes"] {
            assert_eq!(
                plan_verdict(
                    PlanEntry::IntakeInferred,
                    HumanQuestionOutcome::Answer(text.to_string())
                ),
                PlanVerdict::Approved,
                "{text:?} must approve"
            );
        }
    }

    #[test]
    fn a_bare_continuation_at_the_question_approves() {
        for text in ["go", "do it", "proceed", "go ahead", "ship it", "Continue."] {
            assert_eq!(
                plan_verdict(
                    PlanEntry::ModelDuringAct,
                    HumanQuestionOutcome::Answer(text.to_string())
                ),
                PlanVerdict::Approved,
                "{text:?} must approve"
            );
        }
    }

    #[test]
    fn no_declines_with_no_feedback() {
        for text in ["n", "N", "no", "NO"] {
            assert_eq!(
                plan_verdict(
                    PlanEntry::IntakeInferred,
                    HumanQuestionOutcome::Answer(text.to_string())
                ),
                PlanVerdict::StayClamped { feedback: None },
                "{text:?} must decline with no feedback"
            );
        }
    }

    /// #3648: the abandon answers drop the plan instead of staying clamped.
    #[test]
    fn abandon_answers_drop_the_plan() {
        for text in ["abandon", "A", "a", " Abandon "] {
            assert_eq!(
                plan_verdict(
                    PlanEntry::IntakeInferred,
                    HumanQuestionOutcome::Answer(text.to_string())
                ),
                PlanVerdict::Abandoned,
                "{text:?} must abandon"
            );
        }
        // Control: `n` still declines with no feedback — a plain stay.
        assert_eq!(
            plan_verdict(
                PlanEntry::IntakeInferred,
                HumanQuestionOutcome::Answer("n".to_string())
            ),
            PlanVerdict::StayClamped { feedback: None }
        );
    }

    #[test]
    fn anything_else_typed_stays_clamped_and_is_fed_back_verbatim() {
        for text in ["discuss the caching step", "edit", "what about tests?"] {
            assert_eq!(
                plan_verdict(
                    PlanEntry::IntakeInferred,
                    HumanQuestionOutcome::Answer(text.to_string())
                ),
                PlanVerdict::StayClamped {
                    feedback: Some(text.to_string())
                },
                "{text:?} must be kept verbatim as feedback"
            );
        }
    }

    #[test]
    fn every_non_answer_outcome_fails_closed_to_stay_clamped() {
        for outcome in [
            HumanQuestionOutcome::Unavailable,
            HumanQuestionOutcome::Cancelled,
            HumanQuestionOutcome::ExitRequested,
            HumanQuestionOutcome::InputClosed,
            HumanQuestionOutcome::InputFailed,
        ] {
            for entry in [
                PlanEntry::IntakeInferred,
                PlanEntry::ModelDuringAct,
                PlanEntry::OperatorSelected,
            ] {
                assert_eq!(
                    plan_verdict(entry, outcome.clone()),
                    PlanVerdict::StayClamped { feedback: None }
                );
            }
        }
    }

    #[test]
    fn only_model_during_act_resumes_the_same_turn() {
        assert!(PlanEntry::ModelDuringAct.resumes_same_turn());
        assert!(!PlanEntry::IntakeInferred.resumes_same_turn());
        assert!(!PlanEntry::OperatorSelected.resumes_same_turn());
    }

    use crate::config::ShepherdSetting;

    /// One turn of a session whose `shepherd` setting is `now`, recording
    /// every write and every change the operator declined.
    pub(crate) struct Setting {
        now: std::sync::Mutex<Option<ShepherdSetting>>,
        pub(crate) writes: std::sync::Mutex<Vec<ShepherdSetting>>,
        declined: std::sync::Mutex<Vec<ShepherdSetting>>,
    }

    pub(crate) fn session(now: Option<ShepherdSetting>) -> Setting {
        Setting {
            now: std::sync::Mutex::new(now),
            writes: std::sync::Mutex::default(),
            declined: std::sync::Mutex::default(),
        }
    }

    impl PlanModeControl for Setting {
        fn is_plan_mode(&self) -> bool {
            false
        }
        fn set_plan_mode(&self, _: bool) -> Result<(), String> {
            Ok(())
        }
        fn request_exit(&self) -> Result<(), String> {
            Ok(())
        }
        fn take_exit_requested(&self) -> bool {
            false
        }
        fn shepherd(&self) -> Option<ShepherdSetting> {
            *self.now.lock().unwrap()
        }
        fn set_shepherd(&self, to: ShepherdSetting) -> Result<(), String> {
            self.writes.lock().unwrap().push(to);
            *self.now.lock().unwrap() = Some(to);
            Ok(())
        }
        fn shepherd_declined(&self, to: ShepherdSetting) -> bool {
            self.declined.lock().unwrap().contains(&to)
        }
        fn decline_shepherd(&self, to: ShepherdSetting) {
            self.declined.lock().unwrap().push(to);
        }
    }

    /// An operator who gives one scripted outcome to a choice, recording what
    /// was asked. Any other request fails the test: the tools that use this
    /// ask one choice and can be handed no grant.
    pub(crate) struct Operator {
        outcome: HumanQuestionOutcome,
        pub(crate) asked: Vec<(String, Vec<&'static str>)>,
    }

    pub(crate) fn operator(outcome: HumanQuestionOutcome) -> Operator {
        Operator {
            outcome,
            asked: Vec::new(),
        }
    }

    impl newt_policy::permissions::PermissionGate for Operator {
        fn ask_dependency_fetch(
            &mut self,
            _: &newt_policy::caveats::Caveats,
            _: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            panic!("this tool requests no permission grant")
        }
        fn ask(
            &mut self,
            _: &[newt_policy::permissions::PermissionRequest],
        ) -> newt_policy::permissions::PermissionDecision {
            panic!("this tool requests no permission grant")
        }
        fn ask_question(&mut self, _: &str) -> HumanQuestionOutcome {
            panic!("this tool asks a choice, not free text")
        }
        fn ask_choice(
            &mut self,
            question: &str,
            options: &[newt_policy::permissions::ChoiceSpec],
        ) -> HumanQuestionOutcome {
            self.asked
                .push((question.to_string(), options.iter().map(|o| o.id).collect()));
            self.outcome.clone()
        }
    }

    fn set(to: &str) -> serde_json::Value {
        serde_json::json!({ "set": to })
    }

    /// #3440: "can you tell if shepherd mode is on?" The model reads the
    /// setting in force and what it does, and nobody is asked anything.
    #[test]
    fn shepherd_mode_reads_the_setting_without_asking_anyone() {
        for now in ShepherdSetting::ALL {
            let session = session(Some(now));
            let mut operator = operator(HumanQuestionOutcome::Answer("yes".into()));
            for args in [
                serde_json::json!({}),
                serde_json::json!({ "set": null }),
                serde_json::json!({ "set": "" }),
                serde_json::json!({ "set": "  " }),
            ] {
                let out = execute_shepherd_mode(&args, &session, Some(&mut operator));
                assert_eq!(out, format!("shepherd mode is {now}: {}.", now.describe()));
            }
            assert!(operator.asked.is_empty());
            assert!(session.writes.lock().unwrap().is_empty());
        }
    }

    /// #3440: "can you activate shepherd mode on your own?" The model
    /// proposes; the setting moves only on the operator's own yes. The first
    /// choice is `no`, so a bare Enter leaves the setting where it was.
    #[test]
    fn shepherd_mode_changes_only_on_the_operators_yes() {
        use ShepherdSetting::{Off, On};
        for (from, to) in [(Off, On), (On, Off)] {
            for yes in ["yes", "Y", " y "] {
                let session = session(Some(from));
                let mut operator = operator(HumanQuestionOutcome::Answer(yes.into()));
                let out = execute_shepherd_mode(&set(to.as_str()), &session, Some(&mut operator));
                assert_eq!(
                    *session.writes.lock().unwrap(),
                    [to],
                    "{from} to {to}: {out}"
                );
                assert_eq!(
                    out,
                    format!(
                        "the operator agreed; shepherd mode is now {to}: {}.",
                        to.describe()
                    )
                );
                let (question, offered) = &operator.asked[0];
                assert_eq!(offered, &["no", "yes"], "a blank answer must decline");
                assert!(
                    question.contains(&format!("to {to} (now {from})")),
                    "{question}"
                );
                assert!(question.contains(to.describe()), "{question}");
                // Turning it on outlasts this plan, and the question says what
                // that yes then stands for.
                for consequence in ["for this session", "/mode full-auto", "acceptance commands"] {
                    assert_eq!(question.contains(consequence), to == On, "{question}");
                }
            }
            // Esc and Ctrl-C are the operator's own no. Only an operator who
            // could not be reached is reported as absent.
            let declined = &format!(
                "the operator declined; shepherd mode is still {from}. They can run \
                 /flock shepherd {to}."
            );
            let absent = &format!(
                "shepherd_mode: the operator could not be asked; shepherd mode is still {from}. \
                 They can run /flock shepherd {to}."
            );
            for (refusal, said) in [
                (HumanQuestionOutcome::Answer(String::new()), declined),
                (HumanQuestionOutcome::Answer("no".into()), declined),
                (HumanQuestionOutcome::Answer("on".into()), declined),
                (HumanQuestionOutcome::Cancelled, declined),
                (HumanQuestionOutcome::ExitRequested, declined),
                (HumanQuestionOutcome::Unavailable, absent),
                (HumanQuestionOutcome::InputClosed, absent),
                (HumanQuestionOutcome::InputFailed, absent),
            ] {
                let session = session(Some(from));
                let mut operator = operator(refusal.clone());
                let out = execute_shepherd_mode(&set(to.as_str()), &session, Some(&mut operator));
                assert!(session.writes.lock().unwrap().is_empty(), "{refusal:?}");
                assert_eq!(&out, said, "{refusal:?}");
                assert_eq!(operator.asked.len(), 1);
            }
            // No gate at all: the operator cannot be asked, so nothing changes.
            let session = session(Some(from));
            let out = execute_shepherd_mode(&set(to.as_str()), &session, None);
            assert!(session.writes.lock().unwrap().is_empty(), "{out}");
            assert_eq!(&out, absent);
        }
    }

    /// A redundant call is cheap and silent, and a value outside the
    /// setting's vocabulary is refused before anybody is asked.
    #[test]
    fn shepherd_mode_asks_nobody_about_a_change_it_will_not_make() {
        let session = session(Some(ShepherdSetting::On));
        let mut operator = operator(HumanQuestionOutcome::Answer("yes".into()));
        let same = execute_shepherd_mode(&set(" ON "), &session, Some(&mut operator));
        assert_eq!(
            same,
            format!(
                "shepherd mode is already on: {}.",
                ShepherdSetting::On.describe()
            )
        );
        for unknown in [
            set("ask"),
            set("always"),
            serde_json::json!({ "set": true }),
        ] {
            let out = execute_shepherd_mode(&unknown, &session, Some(&mut operator));
            assert_eq!(
                out,
                "shepherd_mode: `set` must be one of off, on; shepherd mode is still on."
            );
        }
        assert!(operator.asked.is_empty());
        assert!(session.writes.lock().unwrap().is_empty());
    }

    /// One no to a value settles it for the turn. A model that asks again, in
    /// any spelling, is told the operator was not asked and how they can
    /// change it themselves, and the operator does not see the question twice.
    /// An operator who could not be reached has not said no.
    #[test]
    fn a_declined_shepherd_change_is_not_put_to_the_operator_twice() {
        let turn = session(Some(ShepherdSetting::Off));
        let mut says_no = operator(HumanQuestionOutcome::Answer(String::new()));
        let first = execute_shepherd_mode(&set("on"), &turn, Some(&mut says_no));
        assert!(first.starts_with("the operator declined; "), "{first}");
        for again in [
            set("on"),
            set("ON"),
            serde_json::json!({ "set": " on ", "why": "the operator will want this" }),
        ] {
            assert_eq!(
                execute_shepherd_mode(&again, &turn, Some(&mut says_no)),
                "the operator already declined a change to on in this turn and is not asked \
                 again; shepherd mode is still off. They can run /flock shepherd on."
            );
        }
        assert_eq!(says_no.asked.len(), 1);
        execute_shepherd_mode(&set("off"), &turn, Some(&mut says_no));
        assert_eq!(says_no.asked.len(), 1, "already off");
        assert!(turn.writes.lock().unwrap().is_empty());

        let turn = session(Some(ShepherdSetting::Off));
        let mut unreachable = operator(HumanQuestionOutcome::Unavailable);
        for _ in 0..2 {
            execute_shepherd_mode(&set("on"), &turn, Some(&mut unreachable));
        }
        assert_eq!(unreachable.asked.len(), 2);
    }

    /// A session with no such setting says so and asks nobody. A write the
    /// session refuses is reported with the setting that is still in force.
    #[test]
    fn shepherd_mode_reports_a_session_that_cannot_hold_or_change_it() {
        let mut operator = operator(HumanQuestionOutcome::Answer("yes".into()));
        let none = session(None);
        for args in [serde_json::json!({}), set("on")] {
            assert_eq!(
                execute_shepherd_mode(&args, &none, Some(&mut operator)),
                "shepherd mode is not available in this session."
            );
        }
        assert!(operator.asked.is_empty());

        /// Reads `off`, and refuses every write the default way.
        struct ReadOnly;
        impl PlanModeControl for ReadOnly {
            fn is_plan_mode(&self) -> bool {
                false
            }
            fn set_plan_mode(&self, _: bool) -> Result<(), String> {
                Ok(())
            }
            fn request_exit(&self) -> Result<(), String> {
                Ok(())
            }
            fn take_exit_requested(&self) -> bool {
                false
            }
            fn shepherd(&self) -> Option<ShepherdSetting> {
                Some(ShepherdSetting::Off)
            }
        }
        assert_eq!(
            execute_shepherd_mode(&set("on"), &ReadOnly, Some(&mut operator)),
            "shepherd_mode: this session has no shepherd setting; shepherd mode is still off."
        );
    }

    /// The schema's values are the setting's own, each with its meaning.
    #[test]
    fn the_shepherd_mode_schema_offers_the_settings_own_vocabulary() {
        let definition = shepherd_mode_tool_definition();
        let set = &definition["function"]["parameters"]["properties"]["set"];
        let offered: Vec<&str> = set["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(offered, ["off", "on"]);
        for setting in ShepherdSetting::ALL {
            let meaning = format!("{setting}: {}", setting.describe());
            assert!(set["description"].as_str().unwrap().contains(&meaning));
        }
    }
}
