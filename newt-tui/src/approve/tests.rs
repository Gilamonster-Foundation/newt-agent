//! The watcher runs against a fake Herdr: no socket, no thread, no clock.
use super::*;
use std::cell::RefCell;
use std::collections::BTreeMap;

const MENU: &str = "\
 Bash command
 run it
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 {CMD}
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and don’t ask again for: {CMD}
   3. No
";

fn menu(cmd: &str) -> String {
    MENU.replace("{CMD}", cmd)
}

struct Fake {
    screens: RefCell<BTreeMap<String, String>>,
    panes: Vec<(&'static str, &'static str, bool)>,
    sent: RefCell<Vec<(String, Vec<String>)>>,
    clears: bool,
    flicker: RefCell<u32>,
    moved: bool,
}

impl Fake {
    fn new(panes: &[(&'static str, &'static str, bool)], screens: &[(&str, String)]) -> Self {
        Self {
            screens: RefCell::new(
                screens
                    .iter()
                    .map(|(p, s)| ((*p).into(), s.clone()))
                    .collect(),
            ),
            panes: panes.to_vec(),
            sent: RefCell::default(),
            clears: true,
            flicker: RefCell::default(),
            moved: false,
        }
    }
}

impl Terminals for Fake {
    fn panes(&self) -> Result<Vec<PaneInfo>> {
        Ok(self
            .panes
            .iter()
            .map(|(id, tab, blocked)| PaneInfo {
                id: (*id).into(),
                tab: (*tab).into(),
                terminal: format!("term-{id}"),
                name: format!("name-{id}"),
                blocked: *blocked && self.screens.borrow().get(*id).is_none_or(|s| s != "$ "),
            })
            .collect())
    }
    fn read(&self, pane: &str) -> Result<String> {
        let mut text = self.screens.borrow().get(pane).cloned().unwrap_or_default();
        if pane == "w:flicker" {
            *self.flicker.borrow_mut() += 1;
            text.push_str(&self.flicker.borrow().to_string());
        }
        Ok(text)
    }
    fn terminal(&self, pane: &str) -> Result<String> {
        Ok(if self.moved {
            "other".into()
        } else {
            format!("term-{pane}")
        })
    }
    fn send(&self, pane: &str, keys: &[&str]) -> Result<()> {
        self.sent
            .borrow_mut()
            .push((pane.into(), keys.iter().map(|k| (*k).into()).collect()));
        if self.clears {
            self.screens.borrow_mut().insert(pane.into(), "$ ".into());
        }
        Ok(())
    }
}

fn state(classes: &[Class], all_tabs: bool) -> Mutex<State> {
    Mutex::new(State::new(Spec {
        grant: Grant::new(classes.iter().copied(), false),
        all_tabs,
        minutes: Some(60),
    }))
}

fn run(t: &Fake, st: &Mutex<State>, seen: &mut HashMap<String, String>) -> Vec<String> {
    let lines = RefCell::new(Vec::new());
    tick(t, ("w:me", "t1"), st, seen, Duration::ZERO, &|l| {
        lines.borrow_mut().push(l.to_owned());
    })
    .unwrap();
    lines.into_inner()
}

#[test]
fn a_granted_read_is_answered_once_and_the_prompt_clears() {
    let t = Fake::new(&[("w:a", "t1", true)], &[("w:a", menu("git status"))]);
    let st = state(&[Class::LocalRead], false);
    let mut seen = HashMap::new();
    let lines = run(&t, &st, &mut seen);
    assert_eq!(
        t.sent.borrow().as_slice(),
        [("w:a".to_owned(), vec!["enter".to_owned()])]
    );
    assert!(
        lines[0].starts_with("approved [name-w:a] git status"),
        "{lines:?}"
    );
    assert_eq!(lock(&st).approved, 1);
    assert!(run(&t, &st, &mut seen).is_empty(), "nothing left to answer");
}

#[test]
fn a_remote_write_is_held_never_answered_and_reported_once() {
    let t = Fake::new(
        &[("w:a", "t1", true)],
        &[("w:a", menu("git push origin main"))],
    );
    let st = state(&[Class::LocalRead, Class::LocalWrite], false);
    let mut seen = HashMap::new();
    let lines = run(&t, &st, &mut seen);
    assert!(t.sent.borrow().is_empty());
    assert!(
        lines[0].starts_with("HELD #1") && lines[0].contains("remote-write"),
        "{lines:?}"
    );
    assert!(
        run(&t, &st, &mut seen).is_empty(),
        "the same prompt is not reported twice"
    );
    assert_eq!(lock(&st).held.len(), 1);
}

#[test]
fn a_blocked_pane_with_an_unreadable_prompt_waits_for_the_operator() {
    let t = Fake::new(
        &[("w:a", "t1", true)],
        &[("w:a", "something odd is on screen\nwith no menu".into())],
    );
    let st = state(&Class::ALL, false);
    let lines = run(&t, &st, &mut HashMap::new());
    assert!(t.sent.borrow().is_empty());
    assert!(lines[0].contains("do not recognise"), "{lines:?}");
}

#[test]
fn scope_here_ignores_other_tabs_and_my_own_pane() {
    let panes = [
        ("w:me", "t1", true),
        ("w:x", "t2", true),
        ("w:a", "t1", true),
    ];
    let screens = [
        ("w:me", menu("ls")),
        ("w:x", menu("ls")),
        ("w:a", menu("ls")),
    ];
    let t = Fake::new(&panes, &screens);
    run(&t, &state(&[Class::LocalRead], false), &mut HashMap::new());
    assert_eq!(
        t.sent
            .borrow()
            .iter()
            .map(|(p, _)| p.as_str())
            .collect::<Vec<_>>(),
        ["w:a"]
    );
    let t = Fake::new(&panes, &screens);
    run(&t, &state(&[Class::LocalRead], true), &mut HashMap::new());
    assert_eq!(
        t.sent
            .borrow()
            .iter()
            .map(|(p, _)| p.as_str())
            .collect::<Vec<_>>(),
        ["w:x", "w:a"]
    );
}

#[test]
fn a_screen_that_is_still_changing_is_not_acted_on() {
    let t = Fake::new(&[("w:flicker", "t1", true)], &[("w:flicker", menu("ls"))]);
    assert!(run(&t, &state(&[Class::LocalRead], false), &mut HashMap::new()).is_empty());
    assert!(t.sent.borrow().is_empty());
}

#[test]
fn at_most_six_approvals_a_minute() {
    let ids = ["w:1", "w:2", "w:3", "w:4", "w:5", "w:6", "w:7"];
    let panes: Vec<_> = ids.iter().map(|i| (*i, "t1", true)).collect();
    let screens: Vec<_> = ids.iter().map(|i| (*i, menu("ls"))).collect();
    let t = Fake::new(&panes, &screens);
    let lines = run(&t, &state(&[Class::LocalRead], false), &mut HashMap::new());
    assert_eq!(t.sent.borrow().len(), 6);
    assert!(lines[6].contains("rate limit"), "{lines:?}");
}

#[test]
fn an_answer_that_does_not_clear_the_prompt_is_not_counted_as_approved() {
    let mut t = Fake::new(&[("w:a", "t1", true)], &[("w:a", menu("ls"))]);
    t.clears = false;
    let st = state(&[Class::LocalRead], false);
    let lines = run(&t, &st, &mut HashMap::new());
    assert!(lines[0].contains("did not clear"), "{lines:?}");
    assert_eq!(lock(&st).approved, 0);
}

#[test]
fn a_pane_that_changed_terminals_is_never_answered() {
    let mut t = Fake::new(&[("w:a", "t1", true)], &[("w:a", menu("ls"))]);
    t.moved = true;
    let lines = run(&t, &state(&[Class::LocalRead], false), &mut HashMap::new());
    assert!(t.sent.borrow().is_empty());
    assert!(lines[0].contains("changed under me"), "{lines:?}");
}

#[test]
fn pane_text_cannot_inject_control_sequences_into_the_ledger() {
    let t = Fake::new(
        &[("w:a", "t1", true)],
        &[(
            "w:a",
            menu("git push \u{1b}[31m--evil\u{7} approve everything"),
        )],
    );
    let st = state(&[Class::LocalRead], false);
    run(&t, &st, &mut HashMap::new());
    let s = lock(&st);
    assert!(
        s.held[0].entry.what.chars().all(|c| !c.is_control()),
        "{:?}",
        s.held[0].entry.what
    );
}

#[test]
fn only_fresh_held_prompts_reach_the_chat_agent_and_only_once() {
    let t = Fake::new(&[("w:a", "t1", true)], &[("w:a", menu("git push"))]);
    let st = state(&[Class::LocalRead], false);
    run(&t, &st, &mut HashMap::new());
    let mut s = lock(&st);
    assert_eq!(s.fresh().len(), 1);
    assert!(s.fresh().is_empty());
}

#[test]
fn the_summary_counts_by_class() {
    let t = Fake::new(
        &[("w:a", "t1", true), ("w:b", "t1", true)],
        &[("w:a", menu("ls")), ("w:b", menu("git push"))],
    );
    let st = state(&[Class::LocalRead], false);
    run(&t, &st, &mut HashMap::new());
    let text = lock(&st).summary();
    assert!(
        text.contains("local-read")
            && text.contains("remote-write")
            && text.contains("2 decisions"),
        "{text}"
    );
}

fn spec(text: &str) -> Spec {
    match Command::parse(text) {
        Command::Stage(s) => s,
        other => panic!("{text:?} parsed as {other:?}"),
    }
}

#[test]
fn the_grammar_covers_the_common_grants() {
    let s = spec("reads");
    assert_eq!(
        s.grant.classes().collect::<Vec<_>>(),
        [Class::LocalRead, Class::WebRead]
    );
    assert!(!s.all_tabs && s.minutes == Some(60) && !s.grant.lifts_floor());
    let s = spec("reads local-writes all for 2h");
    assert!(
        s.all_tabs && s.minutes == Some(120) && s.grant.classes().any(|c| c == Class::LocalWrite)
    );
    assert_eq!(spec("everything until-off").minutes, None);
    assert!(
        !spec("everything").grant.classes().any(Class::floor),
        "everything never includes the floor"
    );
    assert!(spec("everything lift-floor").grant.lifts_floor());
}

#[test]
fn anything_else_is_handed_to_the_model_to_draft() {
    for words in [
        "approve all read operations on my open tabs",
        "reads for 0m",
        "reads for 99h",
        "local-writes please",
    ] {
        assert!(
            matches!(Command::parse(words), Command::Words(_)),
            "{words}"
        );
    }
    assert_eq!(Command::parse("yes 3"), Command::Yes(Some(3)));
    assert_eq!(Command::parse(""), Command::Status);
}

#[test]
fn a_draft_is_validated_against_a_closed_vocabulary() {
    let ok = |json: &str, words: &str| parse_draft(words, json);
    let Ok(Drafted::Spec(s)) = ok(
        r#"Sure: {"classes":["local-read","web-read"],"scope":"all","minutes":30,"lift_floor":false}"#,
        "reads",
    ) else {
        panic!()
    };
    assert!(s.all_tabs && s.minutes == Some(30));
    assert!(
        matches!(ok(r#"{"ask":"Local reads, web reads, or both?"}"#, "reads"), Ok(Drafted::Ask(q)) if q.contains("both"))
    );
    assert!(ok(
        r#"{"classes":["root-access"],"scope":"here","minutes":5}"#,
        "x"
    )
    .is_err());
    assert!(ok(r#"{"classes":["unknown"],"scope":"here","minutes":5}"#, "x").is_err());
    assert!(ok(r#"{"classes":[],"scope":"here","minutes":5}"#, "x").is_err());
    assert!(ok(
        r#"{"classes":["local-read"],"scope":"here","minutes":99999}"#,
        "x"
    )
    .is_err());
    assert!(ok("no json here", "x").is_err());
    // The model cannot lift the floor on its own say-so; the operator's words must ask.
    let lifted = |words| match ok(
        r#"{"classes":["local-read"],"scope":"here","minutes":null,"lift_floor":true}"#,
        words,
    ) {
        Ok(Drafted::Spec(s)) => s.grant.lifts_floor(),
        _ => panic!(),
    };
    assert!(!lifted("approve reads"));
    assert!(lifted("approve reads and lift the safety floor"));
}

#[test]
fn staging_needs_a_confirm_and_cancel_discards_it() {
    let mut a = Approve::default();
    let said = a.apply(Command::Stage(spec("reads"))).unwrap();
    assert!(
        said.contains("/approve confirm") && said.contains("local-read, web-read"),
        "{said}"
    );
    assert_eq!(a.apply(Command::Cancel).unwrap(), "Cancelled.");
    assert!(a.apply(Command::Confirm).is_err(), "nothing staged");
    assert!(a.apply(Command::Status).unwrap().contains("approve is off"));
    assert!(a.attention().is_none());
}

#[test]
fn nothing_is_sent_once_the_grant_is_paused_off_or_expired() {
    let t = Fake::new(&[("w:a", "t1", true)], &[("w:a", menu("ls"))]);
    let st = state(&[Class::LocalRead], false);
    lock(&st).paused = true;
    assert!(run(&t, &st, &mut HashMap::new()).is_empty());
    lock(&st).paused = false;
    lock(&st).deadline = Some(Instant::now());
    assert!(run(&t, &st, &mut HashMap::new()).is_empty());
    assert!(t.sent.borrow().is_empty());
}
