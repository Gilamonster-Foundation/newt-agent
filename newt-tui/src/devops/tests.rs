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
        paused: false,
        typing: false,
        pi_enabled: false,
        pi: None,
    };
    let read = json!({"action":"read"});
    let input = json!({"action":"type","text":"pwd","enter":true});
    assert!(panes
        .call(&read, &|_| panic!())
        .unwrap()
        .contains("operator prompt"));
    assert!(panes.call(&input, &|_| Cancelled).is_err());
    assert!(panes
        .call(&json!({"action":"type","text":"pwd\nexit"}), &|_| panic!())
        .is_err());
    assert!(panes
        .call(&input, &|q| {
            assert!(format!("{:?}", q.definition).contains("and press Enter"));
            revision.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Answer("session".into())
        })
        .is_err());
    assert!(writes.lock().unwrap().is_empty());
    panes.call(&input, &|_| Answer("once".into())).unwrap();
    assert!(panes.call(&input, &|_| Cancelled).is_err());
    panes.call(&input, &|_| Answer("session".into())).unwrap();
    panes
        .call(&json!({"action":"type","text":"pwd"}), &|_| panic!())
        .unwrap();
    panes.configure("revoke").unwrap();
    assert!(panes.call(&input, &|_| Cancelled).is_err());
    panes.configure("pause").unwrap();
    assert!(panes.call(&read, &|_| panic!()).is_err());
    panes.configure("resume").unwrap();
    assert!(panes
        .call(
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
