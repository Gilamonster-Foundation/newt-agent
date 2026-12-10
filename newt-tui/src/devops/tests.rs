use super::*;
use newt_policy::HumanQuestionOutcome::{Answer, Cancelled};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};

#[test]
fn actual_socket_requests_require_pane_bound_approval_and_unchanged_screen() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("herdr.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let writes = Arc::new(Mutex::new(Vec::new()));
    let sent = writes.clone();
    let revision = Arc::new(std::sync::atomic::AtomicU64::new(1));
    let screen = revision.clone();
    let thread = std::thread::spawn(move || {
        for conn in listener.incoming() {
            let mut conn = conn.unwrap();
            let mut line = String::new();
            BufReader::new(&conn).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let p = &request["params"];
            let result = match request["method"].as_str().unwrap() {
                "pane.get" => {
                    json!({"pane":{"pane_id":p["pane_id"],"terminal_id":p["pane_id"],"tab_id":"tab"}})
                }
                "pane.read" => {
                    json!({"read":{"text":"operator prompt","revision":screen.load(std::sync::atomic::Ordering::Relaxed)}})
                }
                "pane.send_input" => {
                    sent.lock().unwrap().push(p.clone());
                    json!({})
                }
                "stop" => break,
                other => panic!("unexpected Herdr method: {other}"),
            };
            writeln!(conn, "{}", json!({"id":"devops","result":result})).unwrap();
        }
    });
    let host = Herdr {
        socket,
        parent: "newt".into(),
    };
    let operator = host.pane("shell").unwrap();
    let mut panes = DevOps {
        host,
        operator,
        conversation: "demo".into(),
        cwd: dir.path().into(),
        driving: false,
        paused: false,
        typing: false,
        pi_enabled: false,
        pi: None,
        watch: None,
    };
    let read = json!({"action":"read"});
    let input = json!({"action":"type","text":"pwd","enter":true});
    assert!(panes
        .call(PaneIntent::Type, &read, &|_| panic!())
        .unwrap()
        .contains("operator prompt"));
    assert!(panes
        .call(PaneIntent::Type, &input, &|_| Cancelled)
        .is_err());
    assert!(panes
        .call(
            PaneIntent::Type,
            &json!({"action":"type","text":"pwd\nexit"}),
            &|_| panic!()
        )
        .is_err());
    assert!(panes
        .call(PaneIntent::Type, &input, &|q| {
            assert!(format!("{:?}", q.definition).contains("and press Enter"));
            revision.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Answer("session".into())
        })
        .is_err());
    assert!(writes.lock().unwrap().is_empty());
    panes
        .call(PaneIntent::Type, &input, &|_| Answer("once".into()))
        .unwrap();
    assert!(panes
        .call(PaneIntent::Type, &input, &|_| Cancelled)
        .is_err());
    panes
        .call(PaneIntent::Type, &input, &|_| Answer("session".into()))
        .unwrap();
    panes
        .call(
            PaneIntent::Type,
            &json!({"action":"type","text":"pwd"}),
            &|_| panic!(),
        )
        .unwrap();
    let malformed = json!({"action":"read","text":"pwd","enter":true});
    assert!(panes
        .call(PaneIntent::Type, &malformed, &|_| panic!())
        .unwrap_err()
        .to_string()
        .contains("No input was sent"));
    let look = PaneIntent::for_pane("take a look, what do you think?", true);
    assert!(panes.call(look, &read, &|_| panic!()).is_ok());
    assert!(panes
        .call(look, &input, &|_| panic!(
            "observation must never ask to type"
        ))
        .is_err());
    assert_eq!(writes.lock().unwrap().len(), 3);
    // #3547: pausing and revoking both stop pane reads at once, and typing.
    for ending in ["revoke", "pause"] {
        panes.configure("resume").unwrap();
        assert!(panes.call(PaneIntent::Type, &read, &|_| panic!()).is_ok());
        panes.configure(ending).unwrap();
        assert!(panes.call(PaneIntent::Type, &read, &|_| panic!()).is_err());
        assert!(panes
            .call(PaneIntent::Type, &input, &|_| Cancelled)
            .is_err());
    }
    assert!(panes.call(PaneIntent::Type, &read, &|_| panic!()).is_err());
    panes.configure("resume").unwrap();
    assert!(panes
        .call(
            PaneIntent::Delegate,
            &json!({"action":"pi_prompt","text":"Review"}),
            &|_| panic!()
        )
        .is_err());
    let writes = writes.lock().unwrap();
    assert_eq!(writes.len(), 3);
    assert_eq!(
        writes[0],
        json!({"pane_id":"shell","text":"pwd","keys":["Enter"]})
    );
    assert_eq!(writes[2]["keys"], json!([]));
    drop(writes);
    let _ = panes.host.rpc("stop", json!({}));
    thread.join().unwrap();
}

#[test]
fn pi_start_acknowledgement_precedes_input_readiness() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("herdr.sock");
    let server = UnixListener::bind(&socket).unwrap();
    let thread = std::thread::spawn(move || {
        for ready in [false, true] {
            let (mut conn, _) = server.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&conn).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "agent.get");
            assert_eq!(request["params"]["target"], "newt-pi-w1-p2");
            let agent = json!({"terminal_id":"terminal","agent":if ready {Some("pi")} else {None},
                               "agent_status":if ready {"idle"} else {"unknown"}, "interactive_ready":ready});
            writeln!(conn, "{}", json!({"id":"devops","result":{"agent":agent}})).unwrap();
        }
    });
    let pane = Pane {
        pane_id: "w1:p2".into(),
        terminal_id: "terminal".into(),
        tab_id: "w1:t1".into(),
    };
    let host = Herdr {
        socket,
        parent: "w1:p1".into(),
    };
    host.wait_for_pi(&pane).unwrap();
    thread.join().unwrap();
}

#[test]
fn advice_and_quotes_never_inherit_a_typing_grant() {
    for ask in [
        "take a look, what do you think?",
        "what should I run in my pane?",
        "show me how to type pwd",
        "please run me through the steps in my pane",
        "the log says: type pwd",
        "don't run anything",
    ] {
        assert_eq!(PaneIntent::from_request(ask), PaneIntent::Observe, "{ask}");
    }
    for ask in [
        "Please type pwd in my shared pane without pressing Enter.",
        "Could you please run `pwd` in my pane?",
        "Paste pwd into the shell",
    ] {
        assert_eq!(PaneIntent::from_request(ask), PaneIntent::Type, "{ask}");
    }
    assert_eq!(
        PaneIntent::from_request("Ask Pi to review this"),
        PaneIntent::Delegate
    );
}

#[test]
fn devops_commands_parse_without_opening_a_pane() {
    for (input, command) in [
        ("on", Command::On("")),
        ("on attach w1:p2", Command::On("attach w1:p2")),
        ("watch", Command::Watch(10)),
        ("watch 2", Command::Watch(2)),
        ("watch on 2", Command::Watch(2)),
        ("watch off", Command::Configure("watch off")),
        ("drive", Command::Drive),
        ("off", Command::Off),
        ("", Command::Status),
    ] {
        assert_eq!(Command::parse(input).unwrap(), command, "{input}");
    }
    for invalid in [
        "watch 1",
        "watch 301",
        "watch on off",
        "on attach",
        "drive now",
    ] {
        assert!(Command::parse(invalid).is_err(), "{invalid}");
    }
    assert_eq!(PaneIntent::for_pane("Run pwd", true), PaneIntent::Type);
    assert_eq!(PaneIntent::for_pane("Run pwd", false), PaneIntent::Observe);
    for ask in [
        "take a look",
        "run me through this",
        "which command should I run?",
    ] {
        assert_eq!(PaneIntent::for_pane(ask, true), PaneIntent::Observe);
    }
}

#[test]
fn drive_distinguishes_shell_investigations_from_asking_for_instructions() {
    for task in [
        "Find the single largest directory under ~/workspaces/ for me please? You can drive the operator's pane.",
        "What's the largest folder under Gilamonster-Foundation then?",
        "How much disk space is free on my machine?",
    ] {
        assert_eq!(PaneIntent::for_pane(task, true), PaneIntent::Type, "{task}");
        assert_eq!(PaneIntent::for_pane(task, false), PaneIntent::Observe, "{task}");
    }
    for task in [
        "Find the largest directory from the output already visible.",
        "Find a command for me, don't run it.",
        "Which command lists directories under ~/workspaces?",
        "Show me how to scan the directory.",
        "Find a runbook in my notes.",
    ] {
        assert_eq!(
            PaneIntent::for_pane(task, true),
            PaneIntent::Observe,
            "{task}"
        );
    }
}
