use super::*;

#[derive(Default)]
struct Fake(Option<Event>);
impl Plugin for Fake {
    fn listen(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
    fn speak(&mut self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
    fn interrupt(&mut self) {
        self.0 = None;
    }
    fn poll(&mut self) -> Option<anyhow::Result<Event>> {
        self.0.take().map(Ok)
    }
}

#[test]
fn review_is_default_and_delivers_one_final_draft() {
    let mut voice = Voice::new(Box::new(Fake(Some(Event::Transcript("  Hello  ".into())))));
    voice.listen(false);
    assert!(matches!(voice.poll(), Some(Delivery::Draft(s)) if s == "Hello"));
    assert!(voice.poll().is_none());
}

#[test]
fn hands_free_can_only_submit_an_ordinary_prompt() {
    for (text, auto) in [
        ("Hello world", true),
        (" /end ", false),
        ("!rm a", false),
        ("exit", false),
        ("quit", false),
        ("/approve", false),
        ("x\n/quit", false),
    ] {
        let mut voice = Voice::new(Box::new(Fake(Some(Event::Transcript(text.into())))));
        voice.listen(true);
        let result = voice.poll();
        assert_eq!(
            matches!(result, Some(Delivery::Submit(_))),
            auto,
            "{text:?}"
        );
        assert_eq!(voice.model().hands_free, auto);
    }
}

#[test]
fn cancellation_retires_the_old_input_and_stops_hands_free() {
    let mut voice = Voice::new(Box::new(Fake(Some(Event::Transcript("late".into())))));
    voice.listen(true);
    voice.stop();
    assert!(voice.poll().is_none());
    assert!(!voice.model().hands_free);
}

#[test]
fn only_confirmed_prose_can_be_spoken() {
    assert_eq!(Reply::from_final("Hello", false).unwrap().0, "Hello");
    for (text, leading) in [
        ("<think>secret</think>Hi", false),
        ("unclosed", true),
        ("abc <thi", false),
        ("~~~sh\npassword\n~~~", false),
        ("  {\"command\":\"abc\"}", false),
        ("[{\"tool\":true}]", false),
        ("\u{000b}leading", false),
        ("", false),
        ("line\u{1b}[31m", false),
        ("\x60\x60\x60sh\nsecret\n\x60\x60\x60", false),
    ] {
        assert!(Reply::from_final(text, leading).is_none(), "{text:?}");
    }
}

#[test]
fn only_normal_turn_endings_can_produce_a_spoken_reply() {
    use crate::TurnEndReason::*;
    for reason in [None, Some(Completed), Some(AwaitingOperator)] {
        assert!(Reply::from_turn("Hello", false, reason).is_some());
    }
    for reason in [
        Failed,
        Cancelled,
        RoundCap,
        RepairExhausted,
        RunAllowance,
        NoProgress,
    ] {
        assert!(Reply::from_turn("Background detail", false, Some(reason)).is_none());
    }
}
