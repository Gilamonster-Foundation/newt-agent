use super::{
    apply_chat_prompt_policy, free_text_form, is_slash_command_at_prompt, PLAN_DISCUSS_QUESTION,
    SLASH_COMMAND_PROMPT_NOTICE,
};
use newt_core::interaction_surface::SurfaceInteraction;
use newt_policy::HumanQuestionOutcome;

fn asking(question: &str) -> SurfaceInteraction {
    SurfaceInteraction::blocking(free_text_form(question))
}

#[test]
fn refuses_slash_commands_as_tool_answers() {
    // Regression: `/exit` typed at a `request_user_input` prompt was sent to
    // the model, which ran it as a shell command -> OCAP denial.
    assert!(is_slash_command_at_prompt("/exit"));
    assert!(is_slash_command_at_prompt("  /quit"));
    assert!(is_slash_command_at_prompt("/model qwen2.5-coder:7b"));
    // A plain answer (even one containing a slash) is a real answer.
    assert!(!is_slash_command_at_prompt("qwen2.5-coder:7b"));
    assert!(!is_slash_command_at_prompt("use a/b testing"));
    assert!(!is_slash_command_at_prompt(""));
    // A whitespace-padded non-slash answer is NOT a command, so
    // `prompt_user_input` returns it verbatim (whitespace preserved) rather
    // than backing out. Detection reads a trim_start view; it never trims the
    // answer itself.
    assert!(!is_slash_command_at_prompt("  indented answer  "));
    assert!(!is_slash_command_at_prompt("   "));
}

#[test]
fn slash_policy_returns_guidance_for_the_surface_that_owns_repaint() {
    let (outcome, notice) = apply_chat_prompt_policy(
        &asking("Which file? "),
        HumanQuestionOutcome::Answer("/help".into()),
    );
    assert_eq!(outcome, HumanQuestionOutcome::Cancelled);
    assert_eq!(notice, Some(SLASH_COMMAND_PROMPT_NOTICE));

    let answer = HumanQuestionOutcome::Answer("  ordinary answer  ".into());
    let (outcome, notice) = apply_chat_prompt_policy(&asking("Which file? "), answer.clone());
    assert_eq!(outcome, answer, "ordinary answers remain byte-exact");
    assert_eq!(notice, None);
}

/// #3370: in the plan approval's discussion field, and only there, a
/// `/flock shepherd` line is an answer: it runs there, a bad argument is refused
/// with the usage, and the approval is asked again. Any other slash command
/// there, and `/flock shepherd` at any other prompt, still backs out.
#[test]
fn the_plan_discussion_keeps_a_shepherding_line_as_its_answer() {
    for line in [
        "/flock shepherd on",
        "/flock\tshepherd\toff",
        "/flock shepherd on off",
    ] {
        let typed = HumanQuestionOutcome::Answer(line.into());
        let (outcome, notice) =
            apply_chat_prompt_policy(&asking(PLAN_DISCUSS_QUESTION), typed.clone());
        assert_eq!((outcome, notice), (typed, None), "{line}");
    }
    for (question, answer) in [
        (PLAN_DISCUSS_QUESTION, "/help"),
        ("Which file? ", "/flock shepherd on"),
    ] {
        let (outcome, notice) = apply_chat_prompt_policy(
            &asking(question),
            HumanQuestionOutcome::Answer(answer.into()),
        );
        assert_eq!(
            outcome,
            HumanQuestionOutcome::Cancelled,
            "{question} {answer}"
        );
        assert_eq!(notice, Some(SLASH_COMMAND_PROMPT_NOTICE));
    }
}
