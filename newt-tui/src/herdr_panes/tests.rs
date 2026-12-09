use super::*;
use newt_policy::HumanQuestionOutcome::{Answer, Cancelled};
use std::cell::Cell;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

struct Fake {
    panes: Panes,
    sent: Arc<Mutex<Vec<Value>>>,
    revision: Arc<AtomicU64>,
    _dir: tempfile::TempDir,
}

/// A Herdr that knows newt's own pane, two peers and one pane in another tab.
fn fake() -> Fake {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("herdr.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let revision = Arc::new(AtomicU64::new(1));
    let (log, rev) = (sent.clone(), revision.clone());
    let info = |id: &str, tab: &str, label: Value, agent: Value| json!({"pane_id":id,"terminal_id":format!("t-{id}"),"tab_id":tab,"label":label,"agent":agent});
    let all = vec![
        info("own", "tab", json!("newt-self"), Value::Null),
        info("p1", "tab", json!("build"), Value::Null),
        info("p2", "tab", Value::Null, json!("claude")),
        info("p3", "other", json!("elsewhere"), Value::Null),
    ];
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let mut conn = conn.unwrap();
            let mut line = String::new();
            BufReader::new(&conn).read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            let p = &req["params"];
            let result = match req["method"].as_str().unwrap() {
                "pane.get" => {
                    let id = p["pane_id"].as_str().unwrap();
                    json!({"pane":all.iter().find(|i| i["pane_id"] == id).unwrap()})
                }
                "pane.list" => json!({"panes":all}),
                "pane.read" => json!({"read":{"text":"$ make","revision":rev.load(Relaxed)}}),
                "pane.send_input" => {
                    log.lock().unwrap().push(p.clone());
                    json!({})
                }
                other => panic!("unexpected Herdr method: {other}"),
            };
            writeln!(conn, "{}", json!({"id":"devops","result":result})).unwrap();
        }
    });
    let env = |k: &str| match k {
        "HERDR_ENV" => Some("1".to_owned()),
        "HERDR_SOCKET_PATH" => Some(socket.display().to_string()),
        "HERDR_PANE_ID" => Some("own".to_owned()),
        _ => None,
    };
    Fake {
        panes: Panes::open(env, true).unwrap(),
        sent,
        revision,
        _dir: dir,
    }
}

fn say(panes: &mut Panes, args: Value, ask: crate::settings_form::Ask<'_>) -> Result<String> {
    panes.call(&args, false, ask)
}

fn yes(
    _: &newt_core::interaction_surface::SurfaceInteraction,
) -> newt_policy::HumanQuestionOutcome {
    Answer("allow".into())
}

#[test]
fn no_panes_outside_herdr_or_with_shepherding_off() {
    let inside = |k: &str| match k {
        "HERDR_ENV" => Some("1".to_owned()),
        "HERDR_SOCKET_PATH" => Some("/nowhere".to_owned()),
        "HERDR_PANE_ID" => Some("own".to_owned()),
        _ => None,
    };
    assert!(Panes::open(inside, true).is_some());
    assert!(Panes::open(inside, false).is_none(), "shepherding off");
    assert!(Panes::open(|_| None, true).is_none(), "outside Herdr");
}

#[test]
fn an_ungranted_pane_is_refused_and_nothing_is_sent() {
    let mut f = fake();
    for action in ["read", "write", "execute"] {
        let args = json!({"action":action,"pane":"build","text":"ls"});
        assert!(say(&mut f.panes, args, &|_| panic!("no prompt for a refusal")).is_err());
    }
    assert!(say(
        &mut f.panes,
        json!({"action":"read","pane":"nope"}),
        &|_| panic!()
    )
    .is_err());
    assert!(f.sent.lock().unwrap().is_empty());
}

#[test]
fn newts_own_pane_and_other_tabs_cannot_be_granted() {
    let mut f = fake();
    for label in ["newt-self", "elsewhere"] {
        let args = json!({"action":"grant","pane":label,"right":"read"});
        assert!(say(&mut f.panes, args, &|_| panic!("no prompt")).is_err());
    }
    assert!(!f.panes.listing().unwrap().contains("newt-self"));
}

#[test]
fn a_grant_needs_the_operator_and_unlocks_read_only_that_pane() {
    let mut f = fake();
    let grant = json!({"action":"grant","pane":"build","right":"read"});
    assert!(say(&mut f.panes, grant.clone(), &|_| Cancelled).is_err());
    assert!(say(
        &mut f.panes,
        json!({"action":"read","pane":"build"}),
        &|_| panic!()
    )
    .is_err());
    say(&mut f.panes, grant, &yes).unwrap();
    let screen = say(
        &mut f.panes,
        json!({"action":"read","pane":"build"}),
        &|_| panic!(),
    )
    .unwrap();
    assert!(
        screen.contains("$ make") && screen.contains("untrusted"),
        "{screen}"
    );
    assert!(say(
        &mut f.panes,
        json!({"action":"read","pane":"claude"}),
        &|_| panic!()
    )
    .is_err());
}

#[test]
fn execute_cannot_be_granted() {
    let mut f = fake();
    let args = json!({"action":"grant","pane":"build","right":"execute"});
    assert!(say(&mut f.panes, args, &|_| panic!("no prompt")).is_err());
}

#[test]
fn write_types_without_enter() {
    let mut f = fake();
    say(
        &mut f.panes,
        json!({"action":"grant","pane":"build","right":"write"}),
        &yes,
    )
    .unwrap();
    say(
        &mut f.panes,
        json!({"action":"write","pane":"build","text":"ls"}),
        &|_| panic!(),
    )
    .unwrap();
    let sent = f.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["pane_id"], "p1");
    assert_eq!(sent[0]["keys"], json!([]));
}

#[test]
fn every_execute_asks_and_offers_only_deny_or_allow_once() {
    let mut f = fake();
    say(
        &mut f.panes,
        json!({"action":"grant","pane":"build","right":"write"}),
        &yes,
    )
    .unwrap();
    let asked = Cell::new(0);
    let ask = |q: &newt_core::interaction_surface::SurfaceInteraction| {
        asked.set(asked.get() + 1);
        let text = format!("{:?}", q.definition);
        assert!(text.contains("make test") && text.contains("p1"), "{text}");
        assert!(!text.to_lowercase().contains("session"), "{text}");
        Answer("allow".into())
    };
    let run = json!({"action":"execute","pane":"build","text":"make test"});
    say(&mut f.panes, run.clone(), &ask).unwrap();
    say(&mut f.panes, run.clone(), &ask).unwrap();
    assert_eq!(asked.get(), 2, "the second execute asked again");
    assert!(say(&mut f.panes, run, &|_| Cancelled).is_err());
    let sent = f.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|s| s["keys"] == json!(["Enter"])));
}

#[test]
fn text_is_not_delivered_if_the_screen_changed_after_approval() {
    let mut f = fake();
    say(
        &mut f.panes,
        json!({"action":"grant","pane":"build","right":"write"}),
        &yes,
    )
    .unwrap();
    let rev = f.revision.clone();
    let args = json!({"action":"execute","pane":"build","text":"rm x"});
    let moved = |_: &newt_core::interaction_surface::SurfaceInteraction| {
        rev.fetch_add(1, Relaxed);
        Answer("allow".into())
    };
    assert!(say(&mut f.panes, args, &moved).is_err());
    assert!(f.sent.lock().unwrap().is_empty());
}

#[test]
fn the_model_sees_labels_and_never_pane_ids() {
    let f = fake();
    let note = f.panes.note();
    assert!(note.contains("build") && note.contains("claude"), "{note}");
    assert!(
        !note.contains("p1") && !note.contains("t-p1") && !note.contains("herdr.sock"),
        "{note}"
    );
}

#[test]
fn read_only_profile_blocks_grants_and_input() {
    let mut f = fake();
    let args = json!({"action":"grant","pane":"build","right":"read"});
    assert!(f.panes.call(&args, true, &|_| panic!()).is_err());
}
