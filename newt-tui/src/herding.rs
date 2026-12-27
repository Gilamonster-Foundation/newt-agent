//! The operator's side of #3746. Keep review text out of the worker
//! prompt and model replies out of the decision controls.
use crate::settings_form::Ask;
use newt_core::agentic::flock::triage::{Edit, Triage};
use newt_core::agentic::flock::{Flock, Herd, Owner, Review};
use newt_core::{ExposureSettings, TurnPromptContext};

pub(crate) fn enabled(exposure: &ExposureSettings, shepherding: bool, interactive: bool) -> bool {
    interactive && shepherding && !exposure.read_only && exposure.operator_visible("herding")
}

pub(crate) fn lead<'a>(
    flock: Option<&'a Flock>,
    owner: Option<Owner>,
    context: Option<&TurnPromptContext>,
    enabled: bool,
) -> Option<Herd<'a>> {
    if !enabled {
        return None;
    }
    Some(flock?.herd(owner?, context?.active().id()))
}

pub(crate) fn local_feedback(workspace: &str, ephemeral: bool) -> Option<Triage> {
    if ephemeral {
        return None;
    }
    Triage::new(
        &newt_core::Config::user_config_dir()?,
        std::path::Path::new(workspace),
    )
    .ok()
}

pub(crate) fn usage() -> Vec<String> {
    vec![
        "/flock triage · show active feedback for this workspace".into(),
        "/flock triage retract ID · remove one decision".into(),
        "/flock triage correct ID approved|denied · replace a decision".into(),
        "/flock triage forget ID · forget all matches for that exact request".into(),
        "/flock triage reset · archive this journal and clear active feedback".into(),
        "If the journal reaches 8 MiB, reset it to record new feedback.".into(),
        "Feedback changes advice only. Every new brief needs a decision.".into(),
    ]
}

pub(crate) fn manage(history: Option<&Triage>, words: &[String]) -> Vec<String> {
    let unavailable = || {
        vec![
            "Feedback unavailable. Persistent chat and a readable workspace journal are required."
                .into(),
        ]
    };
    let Some(history) = history else {
        return unavailable();
    };
    let parts = words.iter().map(String::as_str).collect::<Vec<_>>();
    let edit = match parts.as_slice() {
        [] => {
            return match history.inspect() {
                Ok(rows) if rows.is_empty() => vec![
                    "No active feedback in this workspace. Use /flock triage help for controls."
                        .into(),
                ],
                Ok(mut rows) => {
                    rows.push("Newest first, last 30 days. Use the first ID on each row. See /flock triage help for controls.".into());
                    rows
                }
                Err(_) => unavailable(),
            }
        }
        ["retract", key] => Edit::Retract(key),
        ["correct", key, "approved"] => Edit::Correct(key, true),
        ["correct", key, "denied"] => Edit::Correct(key, false),
        ["forget", key] => Edit::Forget(key),
        ["reset"] => Edit::Reset,
        _ => return usage(),
    };
    match history.edit(edit) {
        Ok(()) => vec![
            "Feedback updated for this workspace. Permissions and pending requests are unchanged."
                .into(),
        ],
        Err(_) => {
            vec!["Could not confirm the update. Check the current IDs and journal with /flock triage.".into()]
        }
    }
}

pub(crate) fn review(request: Review<'_>, ask: Ask<'_>, history: Option<&Triage>) -> Option<bool> {
    let literal =
        |s: &str| newt_core::notes_scan::neutralize_for_display(s).replace('\n', "\n    ");
    let hint = history.and_then(|h| h.explain(&request).ok());
    let question = format!(
        "**Send this model brief to {} once?**\n\n{} Choose **Send once** to approve this brief. The lead model will receive the worker’s reply. The worker keeps its existing access.\n\n**Route and access**\n\n    {}\n    {}\n\n**Brief from the lead model**\n\n    {}",
        request.name, hint.as_deref().unwrap_or("Feedback unavailable."), literal(request.route),literal(request.access),literal(request.brief)
    );
    let granted = match crate::settings_form::ask_once(ask, &question, "Send once").as_deref() {
        Some("allow") => true,
        Some("deny") => false,
        _ => return None,
    };
    if let Some(history) = history.filter(|_| hint.is_some()) {
        if history.remember(&request, granted).is_err() {
            tracing::warn!("Could not save worker feedback. The explicit decision still applies.");
        }
    }
    Some(granted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use newt_policy::HumanQuestionOutcome::{Answer, Cancelled, Unavailable};

    /// #3746. Only an explicit Send once approves this exact worker
    /// and brief. A dismissed dialog stays pending for manual review.
    #[test]
    fn herding_review_quotes_the_brief_and_waits_for_a_human() {
        let request = || Review {
            name: "reader",
            profile: None,
            route: "fixture/model",
            access: "read only",
            brief: "Read two sections.\n**No edits**",
        };
        let decision = review(
            request(),
            &|prompt| {
                let text = &prompt.definition.markdown;
                for expected in [
                    "reader",
                    "fixture/model",
                    "read only",
                    "    **No edits**",
                    "lead model",
                    "Feedback unavailable",
                    "Send once",
                ] {
                    assert!(text.contains(expected), "{text}");
                }
                Answer("allow".into())
            },
            None,
        );
        assert_eq!(decision, Some(true));
        assert_eq!(
            review(request(), &|_| Answer("deny".into()), None),
            Some(false)
        );
        assert_eq!(review(request(), &|_| Cancelled, None), None);
        assert_eq!(review(request(), &|_| Unavailable, None), None);
        assert_ne!(
            review(request(), &|_| Answer(String::new()), None),
            Some(true)
        );
    }

    /// #3746. The advice appears in the review only. It cannot send a
    /// brief, preselect a decision or turn a dismissal into feedback.
    #[test]
    fn herding_feedback_preserves_explicit_decisions_and_edits_in_context() {
        use newt_core::agentic::flock::triage::Profile;
        let temp = tempfile::tempdir().unwrap();
        let history = Triage::new(&temp.path().join("settings"), temp.path()).unwrap();
        let history = Some(&history);
        let member = crate::commands::flock::test_authority();
        let profile = Profile::capture(&member).unwrap();
        let request = || Review {
            name: "reader",
            route: "session/model",
            access: "read only",
            brief: "review the latest diff",
            profile: Some(profile),
        };
        let count = std::cell::Cell::new(0);
        let inspect = |expected: &str, answer: newt_policy::HumanQuestionOutcome| {
            review(
                request(),
                &|prompt| {
                    count.set(count.get() + 1);
                    let text = &prompt.definition.markdown;
                    assert!(text.contains(expected), "{expected:?} absent from {text}");
                    answer.clone()
                },
                history,
            )
        };
        assert_eq!(inspect("No feedback", Answer("allow".into())), Some(true));
        let list = manage(history, &[]);
        let id = list[0].split_whitespace().next().unwrap().to_owned();
        assert_eq!(inspect("Familiar", Cancelled), None);
        assert_eq!(inspect("Familiar", Unavailable), None);
        assert_eq!(inspect("Familiar", Answer(String::new())), None);
        assert_eq!(manage(history, &[]), list);
        let command = |args: &[&str]| {
            let reply = crate::commands::flock::run(
                &format!("/flock triage {}", args.join(" ")),
                None,
                false,
                || panic!("editing feedback requested a worker"),
            );
            assert!(reply.started.is_none() && reply.review.is_none());
            manage(history, &reply.triage.unwrap())
        };
        assert!(command(&["correct", &id, "denied"])[0].contains("updated"));
        assert_eq!(inspect("Denied before", Cancelled), None);
        let list = manage(history, &[]);
        let id = list[0].split_whitespace().next().unwrap();
        assert!(command(&["retract", id])[0].contains("updated"));
        assert_eq!(inspect("No feedback", Answer("deny".into())), Some(false));
        assert_eq!(inspect("Denied before", Answer("allow".into())), Some(true));
        assert_eq!(inspect("Mixed feedback", Cancelled), None);
        let list = manage(history, &[]);
        let id = list[0].split_whitespace().next().unwrap();
        assert!(command(&["forget", id])[0].contains("updated"));
        assert_eq!(inspect("No feedback", Answer("allow".into())), Some(true));
        assert!(command(&["reset"])[0].contains("updated"));
        assert_eq!(inspect("No feedback", Cancelled), None);
        assert_eq!(count.get(), 10);
        assert!(local_feedback("ignored", true).is_none());
        assert!(manage(None, &[])[0].contains("unavailable"));
    }

    /// #3746. Failure to open local evidence cannot block a normal
    /// explicit decision or create a permission.
    #[test]
    fn herding_feedback_unavailable_still_requires_the_operator() {
        let temp = tempfile::tempdir().unwrap();
        let settings = temp.path().join("file");
        std::fs::write(&settings, "not a directory").unwrap();
        let state = Triage::new(&settings, temp.path()).unwrap();
        let member = crate::commands::flock::test_authority();
        let request = || Review {
            name: "scout",
            route: "session/model",
            access: "read only",
            brief: "read",
            profile: newt_core::agentic::flock::triage::Profile::capture(&member).ok(),
        };
        let history = Some(&state);
        for (answer, expected) in [
            (Cancelled, None),
            (Answer("deny".into()), Some(false)),
            (Answer("allow".into()), Some(true)),
        ] {
            let decision = review(
                request(),
                &|prompt| {
                    assert!(prompt.definition.markdown.contains("Feedback unavailable"));
                    answer.clone()
                },
                history,
            );
            assert_eq!(decision, expected);
        }
        assert_eq!(
            std::fs::read_to_string(&settings).unwrap(),
            "not a directory"
        );
    }

    #[test]
    fn herding_requires_interactive_shepherding_and_operator_exposure() {
        let mut exposure = ExposureSettings::default();
        assert!(enabled(&exposure, true, true));
        assert!(!enabled(&exposure, false, true));
        assert!(!enabled(&exposure, true, false));
        exposure.allow_list = Some(vec!["read_file".into()]);
        assert!(!enabled(&exposure, true, true));
        exposure.allow_list = None;
        exposure.read_only = true;
        assert!(!enabled(&exposure, true, true));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:07 EST | Date: 2026-12-27
