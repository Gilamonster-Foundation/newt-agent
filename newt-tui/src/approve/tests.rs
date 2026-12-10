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
                agent: true,
            })
            .collect())
    }
    fn read(&self, pane: &str) -> Result<String> {
        let mut text = self.screens.borrow().get(pane).cloned().unwrap_or_default();
        if pane == "w:flicker" {
            *self.flicker.borrow_mut() += 1;
            text.push_str(&self.flicker.borrow().to_string());
        }
        if pane == "w:blink" {
            // A blinking mark far above the dialog, as Claude Code draws one.
            *self.flicker.borrow_mut() += 1;
            let mark = if self.flicker.borrow().is_multiple_of(2) {
                "⏺"
            } else {
                " "
            };
            text = format!(
                "{mark} Creating empty file\n{}\n{text}",
                "output line\n".repeat(20)
            );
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
    let text = lock(&st).summary(false);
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
    for (arg, cmd) in [
        ("yes", Command::Yes(None)),
        ("yes 3", Command::Yes(Some(3))),
        ("pause", Command::Pause),
        ("resume", Command::Resume),
        ("off", Command::Off),
    ] {
        assert_eq!(Command::parse(arg), cmd);
    }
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

fn local_command(a: &mut Approve, line: &str) -> Result<String> {
    let ("herdr", action, arg) = crate::slash_parts(line) else {
        panic!("{line}")
    };
    a.command(
        action,
        arg,
        |_| panic!("unexpected model call: {line}"),
        |_| panic!("unexpected receipt: {line}"),
    )
}

#[test]
fn staging_needs_a_confirm_and_cancel_discards_it() {
    let mut a = Approve::default();
    let said = local_command(&mut a, "/herdr approve reads").unwrap();
    assert!(
        said.contains("/herdr approve confirm") && said.contains("local-read, web-read"),
        "{said}"
    );
    assert_eq!(
        local_command(&mut a, "/herdr approve cancel").unwrap(),
        "Cancelled."
    );
    assert!(
        local_command(&mut a, "/herdr approve confirm").is_err(),
        "nothing staged"
    );
    assert!(local_command(&mut a, "/herdr audit status")
        .unwrap()
        .contains("approve is off"));
    assert!(a.attention().is_none());
}

#[test]
fn herdr_approve_drafts_the_operators_words_before_confirmation() {
    let mut a = Approve::default();
    let ("herdr", action, arg) = crate::slash_parts("/herdr approve watch my reads") else {
        unreachable!()
    };
    let answer = a
        .command(
            action,
            arg,
            |words| {
                assert_eq!(words, "watch my reads");
                Ok(Drafted::Spec(spec("reads")))
            },
            |_| panic!("a draft cannot start the watcher"),
        )
        .unwrap();
    assert!(answer.contains("/herdr approve confirm"));
    assert_eq!(a.pending, Some(spec("reads")));
    assert!(a.run.is_none());
}

#[test]
fn herdr_audit_reads_the_ledger_and_leaves_held_prompts_for_the_operator() {
    let state = Arc::new(state(&[Class::LocalRead], false));
    let panes = [("w:a", "t1", true), ("w:b", "t1", true)];
    let t = Fake::new(&panes, &[("w:a", menu("ls")), ("w:b", menu("git push"))]);
    run(&t, &state, &mut HashMap::new());
    lock(&state).sink = Some(Box::new(|_| panic!("audit wrote a decision")));
    let mut a = Approve {
        pending: Some(spec("web-reads")),
        run: Some(Running {
            state: state.clone(),
            stop: Arc::default(),
            job: crate::chat::BackgroundJob::polling("approve".into()),
            thread: None,
            host: Herdr {
                socket: "unused".into(),
                parent: "w:me".into(),
            },
        }),
    };
    let report = local_command(&mut a, "/herdr audit").unwrap();
    for (view, fact) in [
        ("status", "1 approved · 1 waiting"),
        ("held", "#1 [name-w:b] git push (remote-write)"),
        ("summary", "[name-w:a] ls"),
    ] {
        let section = local_command(&mut a, &format!("/herdr audit {view}")).unwrap();
        assert!(section.contains(fact) && report.contains(fact), "{section}");
    }
    assert!(
        report.contains("remote-write is not in your grant"),
        "{report}"
    );
    for arg in ["yes 1", "confirm", "off", "cancel", "reads"] {
        assert!(local_command(&mut a, &format!("/herdr audit {arg}")).is_err());
    }
    assert_eq!(a.pending, Some(spec("web-reads")));
    let s = lock(&state);
    assert_eq!(s.ledger.len(), 2);
    assert_eq!(s.held.len(), 1);
    assert!(!s.held[0].told);
    drop(s);
    for action in ["pause", "resume", "off"] {
        let mut recorded = None;
        a.command(
            "approve",
            action,
            |_| panic!("unexpected model call"),
            |op| recorded = Some(op),
        )
        .unwrap();
        assert_eq!(recorded, Some(action));
        assert_eq!(lock(&state).paused, action != "resume");
    }
    assert!(a.run.is_none());
    assert!(a.pending.is_none());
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

fn dock_text(
    st: &Mutex<State>,
    after: Duration,
) -> Vec<(String, Option<crate::agent_list::Pulse>)> {
    lock(st)
        .dock(Instant::now() + after)
        .into_iter()
        .map(|l| (l.text, l.pulse))
        .collect()
}

#[test]
fn the_dock_has_a_summary_row_and_one_pulsing_row_per_watched_pane() {
    let panes = [
        ("w:a", "t1", true),
        ("w:b", "t1", true),
        ("w:c", "t1", false),
        ("w:x", "t2", true),
    ];
    let screens = [
        ("w:a", menu("ls")),
        ("w:b", menu("git push")),
        ("w:c", String::new()),
        ("w:x", menu("ls")),
    ];
    let t = Fake::new(&panes, &screens);
    let st = state(&[Class::LocalRead], false);
    run(&t, &st, &mut HashMap::new());
    let rows = dock_text(&st, Duration::ZERO);
    assert!(
        rows[0].0.starts_with("❯ approve · local-read · this tab"),
        "{rows:?}"
    );
    assert!(
        rows[0].0.contains("1 approved") && rows[0].0.contains("1 waiting for you"),
        "{rows:?}"
    );
    assert_eq!(
        rows.len(),
        4,
        "a summary and the three agent panes in this tab, not the other tab's: {rows:?}"
    );
    let pulses = |name: &str| rows.iter().find(|(t, _)| t.contains(name)).unwrap().clone();
    assert!(pulses("name-w:a").0.contains("approved ls") && pulses("name-w:a").1.is_some());
    assert!(pulses("name-w:b").0.contains("HELD #1") && pulses("name-w:b").1.is_some());
    assert!(pulses("name-w:c").0.ends_with("watching") && pulses("name-w:c").1.is_none());
    assert!(
        rows[1..].iter().all(|(t, _)| t.chars().nth(2) == Some('●')),
        "the mark is the third character: {rows:?}"
    );
}

#[test]
fn a_pulse_fades_and_a_note_gives_way_to_the_pane_state() {
    let t = Fake::new(&[("w:a", "t1", true)], &[("w:a", menu("ls"))]);
    let st = state(&[Class::LocalRead], false);
    let mut seen = HashMap::new();
    run(&t, &st, &mut seen);
    run(&t, &st, &mut seen); // the next pass sees the pane unblocked
    use crate::agent_list::Pulse;
    assert!(matches!(
        dock_text(&st, Duration::ZERO)[1].1,
        Some(Pulse::Flash(_))
    ));
    assert_eq!(
        dock_text(&st, Duration::from_secs(1))[1].1,
        Some(Pulse::Warm)
    );
    let calm = dock_text(&st, Duration::from_secs(10));
    assert!(
        calm[1].1.is_none() && calm[1].0.contains("approved ls"),
        "{calm:?}"
    );
    assert!(dock_text(&st, Duration::from_secs(120))[1]
        .0
        .ends_with("watching"));
}

#[test]
fn every_decision_is_written_to_the_ledger_sink_with_secrets_redacted() {
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let out = lines.clone();
    let st = state(&[Class::LocalRead], false);
    lock(&st).sink = Some(Box::new(move |l| out.lock().unwrap().push(l.to_owned())));
    let panes = [("w:a", "t1", true), ("w:b", "t1", true)];
    let screens = [
        ("w:a", menu("echo Bearer abcdefghij0123456789")),
        ("w:b", menu("git push origin main")),
    ];
    run(&Fake::new(&panes, &screens), &st, &mut HashMap::new());
    let written = lines.lock().unwrap().clone();
    assert_eq!(written.len(), 2, "{written:?}");
    let first: Value = serde_json::from_str(&written[0]).unwrap();
    assert_eq!(
        (first["approved"].clone(), first["class"].clone()),
        (json!(true), json!("local-read"))
    );
    assert!(first["unix"].as_u64().unwrap() > 1_700_000_000);
    assert!(
        !written[0].contains("abcdefghij0123456789") && written[0].contains("[REDACTED]"),
        "{}",
        written[0]
    );
    let second: Value = serde_json::from_str(&written[1]).unwrap();
    assert_eq!(
        (second["approved"].clone(), second["class"].clone()),
        (json!(false), json!("remote-write"))
    );
}

#[test]
fn a_job_draws_its_dock_only_while_it_runs() {
    let job = crate::chat::BackgroundJob::polling("approve".into()).with_dock(|| {
        vec![crate::agent_list::ListLine {
            text: "❯ approve".into(),
            pulse: None,
        }]
    });
    assert_eq!(job.dock_lines().len(), 1);
    job.finish();
    assert!(job.dock_lines().is_empty());
}

#[test]
fn a_blinking_mark_in_the_scrollback_does_not_stop_the_dialog_settling() {
    let t = Fake::new(
        &[("w:blink", "t1", true)],
        &[("w:blink", menu("touch a.txt"))],
    );
    let st = state(&[Class::LocalWrite], false);
    let lines = run(&t, &st, &mut HashMap::new());
    assert!(lines[0].starts_with("approved"), "{lines:?}");
    assert_eq!(t.sent.borrow().len(), 1);
}

#[test]
fn a_held_prompt_is_answered_once_with_the_one_shot_yes_and_logged_by_its_class() {
    let t = Fake::new(&[("w:a", "t1", true)], &[("w:a", menu("rm old.txt"))]);
    let st = state(&[Class::LocalWrite], false);
    run(&t, &st, &mut HashMap::new());
    assert!(t.sent.borrow().is_empty(), "the floor held it");
    let said = answer_held(&t, &st, Some(1)).unwrap();
    assert_eq!(said, "Answered once: rm old.txt");
    assert_eq!(
        t.sent.borrow().as_slice(),
        [("w:a".to_owned(), vec!["enter".to_owned()])]
    );
    let s = lock(&st);
    assert!(
        s.held.is_empty() && s.approved == 0,
        "an operator's yes is not an auto-approval"
    );
    let last = s.ledger.back().unwrap();
    assert_eq!(
        (last.class, last.pane.as_str(), last.approved),
        (Class::Destructive, "name-w:a", true)
    );
}

#[test]
fn a_held_prompt_that_changed_is_never_answered() {
    let t = Fake::new(&[("w:a", "t1", true)], &[("w:a", menu("rm old.txt"))]);
    let st = state(&[Class::LocalWrite], false);
    run(&t, &st, &mut HashMap::new());
    t.screens
        .borrow_mut()
        .insert("w:a".into(), menu("rm something-else.txt"));
    assert!(answer_held(&t, &st, Some(1))
        .unwrap_err()
        .to_string()
        .contains("changed"));
    assert!(t.sent.borrow().is_empty());
    assert!(
        answer_held(&t, &st, Some(9)).is_err(),
        "no such held prompt"
    );
}

/// Wraps the fake so the world changes on the read just before the answer.
struct Late {
    inner: Fake,
    reads: std::cell::Cell<u32>,
    st: Arc<Mutex<State>>,
    change_screen: Option<String>,
    tighten: bool,
}

impl Terminals for Late {
    fn panes(&self) -> Result<Vec<PaneInfo>> {
        self.inner.panes()
    }
    fn read(&self, pane: &str) -> Result<String> {
        self.reads.set(self.reads.get() + 1);
        if self.reads.get() == 3 {
            if self.tighten {
                lock(&self.st).spec.grant = Grant::new([], false);
            }
            if let Some(s) = &self.change_screen {
                self.inner
                    .screens
                    .borrow_mut()
                    .insert(pane.into(), s.clone());
            }
        }
        self.inner.read(pane)
    }
    fn terminal(&self, pane: &str) -> Result<String> {
        self.inner.terminal(pane)
    }
    fn send(&self, pane: &str, keys: &[&str]) -> Result<()> {
        self.inner.send(pane, keys)
    }
}

fn late(change_screen: Option<String>, tighten: bool) -> (Late, Arc<Mutex<State>>) {
    let st = Arc::new(state(&[Class::LocalRead], false));
    let t = Late {
        inner: Fake::new(&[("w:a", "t1", true)], &[("w:a", menu("ls"))]),
        reads: std::cell::Cell::new(0),
        st: Arc::clone(&st),
        change_screen,
        tighten,
    };
    (t, st)
}

fn run_late(t: &Late, st: &Mutex<State>) -> Vec<String> {
    let lines = RefCell::new(Vec::new());
    tick(
        t,
        ("w:me", "t1"),
        st,
        &mut HashMap::new(),
        Duration::ZERO,
        &|l| {
            lines.borrow_mut().push(l.to_owned());
        },
    )
    .unwrap();
    lines.into_inner()
}

#[test]
fn a_screen_that_changed_after_the_decision_is_not_answered() {
    let (t, st) = late(Some(menu("git push --force")), false);
    let lines = run_late(&t, &st);
    assert!(t.inner.sent.borrow().is_empty(), "{lines:?}");
    assert!(lines[0].contains("screen changed"), "{lines:?}");
}

#[test]
fn a_grant_tightened_mid_pass_is_honoured_before_the_answer() {
    let (t, st) = late(None, true);
    let lines = run_late(&t, &st);
    assert!(t.inner.sent.borrow().is_empty(), "{lines:?}");
    assert!(lines[0].contains("grant changed"), "{lines:?}");
}

#[test]
fn agent_name_falls_back_to_agent_session() {
    let blocked = |v: Value| pane_info(&v);
    let newt = blocked(json!({"pane_id":"a","agent":"newt","agent_status":"blocked"}));
    let claude =
        blocked(json!({"pane_id":"b","agent_session":{"agent":"claude"},"agent_status":"blocked"}));
    let shell = blocked(json!({"pane_id":"c","agent_status":"blocked"}));
    let idle =
        blocked(json!({"pane_id":"d","agent_session":{"agent":"codex"},"agent_status":"idle"}));
    assert!(newt.blocked && claude.blocked && claude.agent);
    assert!(!shell.blocked && !shell.agent);
    assert!(idle.agent && !idle.blocked);
}
