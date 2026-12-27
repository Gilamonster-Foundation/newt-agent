mod member_hooks {
    use super::*;
    use crate::agentic::{MemberToolAction, MemberToolHook};
    use serde_json::{json, Value};

    fn member(server: &MockServer, workspace: &std::path::Path, names: &[&str]) -> TurnDriver {
        let mut config = cfg(&server.uri());
        config.workspace = workspace.to_str().unwrap().to_owned();
        let tools = names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        config.exposure = config.exposure.for_member(Some(&tools), &config.caveats);
        TurnDriver::new(config)
    }

    fn call(name: &str, args: Value) -> Value {
        json!({"function":{"name":name,"arguments":args}})
    }

    async fn requests(server: &MockServer) -> Vec<Value> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| r.body_json().unwrap())
            .collect()
    }

    fn results(request: &Value) -> Vec<&str> {
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .map(|m| m["content"].as_str().unwrap())
            .collect()
    }

    /// #2955. After cancellation the receipt remains inspectable but
    /// the old brief must be closed before the next turn is admitted.
    #[tokio::test]
    async fn cancelling_a_member_freezes_its_final_tool_receipt() {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let (ready, mut pending) = tokio::sync::mpsc::channel(1);
        Mock::given(path("/api/chat"))
            .respond_with(move |_: &Request| {
                ready.try_send(()).unwrap();
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(30))
                    .set_body_json(json!({"message":{"content":"late"}}))
            })
            .mount(&server)
            .await;
        let mut driver = member(&server, dir.path(), &["read_file", "list_dir"]);
        driver.submit("Read data.txt").unwrap();
        crate::test_guard::hang_guarded("the member's first request", pending.recv())
            .await
            .unwrap();
        driver.retain_member_tools(&["read_file".into()]);
        let receipt = driver.member_loadout().unwrap();
        assert_eq!(receipt.tools.len(), 1);
        driver.cancel();
        assert!(matches!(driver.poll(), TurnStatus::Idle));
        driver.retain_member_tools(&[]);
        assert_eq!(driver.member_loadout(), Some(receipt));
    }

    /// #2955. A cached read and an in-loop budget report used to skip dispatch.
    /// Pause the mock provider between requests to narrow the real driver's
    /// live brief. A real file gives the cache a verifiable, unchanged read.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retained_tools_control_cached_and_in_loop_calls_until_the_next_brief() {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("data.txt"), "first evidence").unwrap();
        let (seen, mut pending) = tokio::sync::mpsc::channel(1);
        let (resume, wait) = std::sync::mpsc::channel();
        let wait = std::sync::Mutex::new(wait);
        let round = AtomicUsize::new(0);
        Mock::given(path("/api/chat"))
            .respond_with(move |_: &Request| {
                let read = call("read_file", json!({"path":"data.txt"}));
                let message = match round.fetch_add(1, Ordering::SeqCst) {
                    0 => json!({"content":"","tool_calls":[read]}),
                    1 => {
                        seen.try_send(()).unwrap();
                        crate::test_guard::recv_guarded(&wait.lock().unwrap(), "release of the next reply");
                        json!({"content":"","tool_calls":[read, call("get_context_remaining",json!({}))]})
                    }
                    _ => json!({"content":"finished"}),
                };
                ResponseTemplate::new(200).set_body_json(json!({"message":message}))
            })
            .mount(&server).await;
        let role = ["read_file", "get_context_remaining", "list_dir"];
        let mut driver = member(&server, dir.path(), &role);
        driver.submit("Read data.txt and report").unwrap();
        crate::test_guard::hang_guarded("the next member request", pending.recv())
            .await
            .unwrap();
        let mut before = driver.member_loadout().unwrap();
        let original = before.id;
        before.tools.clear();
        assert_eq!(driver.member_loadout().unwrap().tools.len(), role.len());
        driver.retain_member_tools(&["list_dir".to_owned()]);
        let smaller = driver.member_loadout().unwrap();
        assert_ne!(smaller.id, original);
        driver.retain_member_tools(&role.map(String::from));
        assert_eq!(driver.member_loadout().unwrap(), smaller);
        resume.send(()).unwrap();
        assert!(matches!(
            pump_to_done(&mut driver).await,
            TurnStatus::Completed(_)
        ));
        driver.submit("Finish").unwrap();
        assert!(matches!(
            pump_to_done(&mut driver).await,
            TurnStatus::Completed(_)
        ));
        let requests = requests(&server).await;
        assert_eq!(requests.len(), 4);
        for name in &role[..2] {
            assert!(advertised_tool(&requests[..2], name));
            assert!(!advertised_tool(&requests[2..3], name));
            assert!(advertised_tool(&requests[3..], name));
        }
        assert_eq!(driver.member_loadout().unwrap().id, original);
        let output = results(&requests[2]);
        assert_eq!(output.len(), 3, "{output:?}");
        assert_eq!(output[0], "first evidence");
        assert!(
            output[1..].iter().all(|s| s.contains("not available")),
            "{output:?}"
        );
    }

    struct Limits;
    impl MemberToolHook for Limits {
        fn before_call(&self, name: &str, args: &Value) -> MemberToolAction {
            match name {
                "read_file" if args["path"] == "lines.txt" => MemberToolAction::LimitReadLines(2),
                "write_file" => MemberToolAction::Cancel,
                "grep" => MemberToolAction::LimitGrepResults(1),
                _ => MemberToolAction::Proceed,
            }
        }

        fn redact_result(&self, name: &str, _args: &Value, result: &str) -> bool {
            name == "get_context_remaining" || result.contains("omit this result")
        }
    }

    /// #2955. One hook covers the entire validated batch. Verify a cancelled
    /// write left the real file intact and grep ran with the smaller limit.
    #[tokio::test]
    async fn member_hooks_only_narrow_one_brief_and_keep_the_next_call_usable() {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("data.txt");
        let data = "sample one\nsample two\n";
        std::fs::write(&file, data).unwrap();
        std::fs::write(dir.path().join("omit.txt"), "omit this result").unwrap();
        let round = AtomicUsize::new(0);
        Mock::given(path("/api/chat"))
            .respond_with(move |_: &Request| {
                let read = call("read_file",json!({"path":"omit.txt"}));
                let message = match round.fetch_add(1, Ordering::SeqCst) {
                    0 => json!({"content":"","tool_calls":[
                        call("write_file",json!({"path":"data.txt","content":"cancelled"})),
                        call("grep",json!({"path":"data.txt","pattern":"sample","max_results":"3"})),
                        read,
                        call("get_context_remaining",json!({})),
                        call("read_file",json!({"path":"data.txt"})),
                    ]}),
                    2 => json!({"content":"","tool_calls":[read]}),
                    _ => json!({"content":"finished"}),
                };
                ResponseTemplate::new(200).set_body_json(json!({"message":message}))
            })
            .mount(&server).await;
        let mut driver = member(
            &server,
            dir.path(),
            &["read_file", "write_file", "grep", "get_context_remaining"],
        );
        driver
            .submit_with_member_hook("Check data.txt", Limits)
            .unwrap();
        let TurnStatus::Completed(first) = pump_to_done(&mut driver).await else {
            panic!("first turn failed")
        };
        assert_eq!(std::fs::read_to_string(&file).unwrap(), data);
        let original = driver.member_loadout().unwrap();
        assert!(!first.tool_events[0].ok);
        assert!(first.tool_events[1..].iter().all(|event| event.ok));
        driver.submit("Read omit.txt").unwrap();
        assert!(matches!(
            pump_to_done(&mut driver).await,
            TurnStatus::Completed(_)
        ));
        assert_eq!(driver.member_loadout().unwrap(), original);
        let requests = requests(&server).await;
        assert_eq!(requests.len(), 4);
        let output = results(&requests[1]);
        assert_eq!(output.len(), 5, "{output:?}");
        assert!(output[0].contains("cancelled"));
        assert!(
            output[1].contains("sample one") && !output[1].contains("sample two"),
            "{output:?}"
        );
        assert!(output[2].contains("redacted"));
        assert!(output[3].contains("redacted"));
        assert_eq!(output[4], data);
        assert!(!requests[1].to_string().contains("omit this result"));
        assert_eq!(
            results(&requests[3]).last().copied(),
            Some("omit this result")
        );
    }

    #[tokio::test]
    async fn an_operator_turn_cannot_silently_ignore_a_member_hook() {
        let server = MockServer::start().await;
        let mut driver = TurnDriver::new(cfg(&server.uri()));
        assert!(matches!(
            driver.submit_with_member_hook("task", Limits),
            Err(TurnDriverError::NotMember)
        ));
        assert!(!driver.is_running());
        assert!(driver.transcript().is_empty());
    }

    /// #2955. Repeated reads are eligible for a cache hit. Redaction and
    /// cancellation must still run for each call, even in the same reply.
    #[tokio::test]
    async fn the_host_controls_each_cached_result_independently() {
        struct Repeated(AtomicUsize);
        impl MemberToolHook for Repeated {
            fn before_call(&self, _name: &str, _args: &Value) -> MemberToolAction {
                if self.0.fetch_add(1, Ordering::SeqCst) == 2 {
                    MemberToolAction::Cancel
                } else {
                    MemberToolAction::Proceed
                }
            }
            fn redact_result(&self, _name: &str, _args: &Value, _result: &str) -> bool {
                self.0.load(Ordering::SeqCst) == 2
            }
        }
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("data.txt"), "cached evidence").unwrap();
        let round = AtomicUsize::new(0);
        Mock::given(path("/api/chat"))
            .respond_with(move |_: &Request| {
                let message = if round.fetch_add(1, Ordering::SeqCst) == 0 {
                    let reads = vec![call("read_file", json!({"path":"data.txt"})); 4];
                    json!({"content":"","tool_calls":reads})
                } else {
                    json!({"content":"finished"})
                };
                ResponseTemplate::new(200).set_body_json(json!({"message":message}))
            })
            .mount(&server)
            .await;
        let mut driver = member(&server, dir.path(), &["read_file"]);
        driver
            .submit_with_member_hook("Read data.txt", Repeated(AtomicUsize::new(0)))
            .unwrap();
        let TurnStatus::Completed(outcome) = pump_to_done(&mut driver).await else {
            panic!("turn failed")
        };
        let requests = requests(&server).await;
        let output = results(&requests[1]);
        assert_eq!(output.len(), 4, "{output:?}");
        assert_eq!(output[0], "cached evidence");
        assert!(outcome.tool_events[1].from_cache);
        assert!(output[1].contains("redacted"), "{output:?}");
        assert!(!outcome.tool_events[2].ok);
        assert!(output[2].contains("cancelled"));
        assert_eq!(output[3], "cached evidence");
    }

    /// #2955. SmartHarness has read_file, but deliberately omits grep.
    /// Use a real pager to check the request ceiling and the model output.
    #[tokio::test]
    async fn a_smart_brief_caps_each_file_page_without_enabling_grep() {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("lines.txt"),
            "first row\nsecond row\nlast row\n",
        )
        .unwrap();
        let round = AtomicUsize::new(0);
        Mock::given(path("/api/chat"))
            .respond_with(move |_: &Request| {
                let message = if round.fetch_add(1, Ordering::SeqCst) == 0 {
                    json!({"role":"assistant","content":"","tool_calls":[
                        call("read_file", json!({"path":"lines.txt"})),
                        call("read_file", json!({"path":"lines.txt","offset":2,"limit":"1"})),
                    ]})
                } else {
                    json!({"role":"assistant","content":"finished"})
                };
                ResponseTemplate::new(200).set_body_json(json!({"message":message,"done":true}))
            })
            .mount(&server)
            .await;

        let mut driver = member(&server, dir.path(), &["read_file", "grep"]);
        driver.config.smart_harness = Some(Arc::new(
            crate::agentic::smart_harness::SmartHarness::new(
                agent_harness::Session::new(crate::test_guard::unbudgeted_session_config())
                    .unwrap(),
                Arc::new(|_| Box::pin(async { Ok(("\"answer\"".to_string(), None)) })),
                Default::default(),
            )
            .unwrap(),
        ));
        driver
            .submit_with_member_hook("Read lines.txt", Limits)
            .unwrap();
        let TurnStatus::Completed(outcome) = pump_to_done(&mut driver).await else {
            panic!("turn failed")
        };
        assert_eq!(outcome.error, None);
        let requests = requests(&server).await;
        assert!(advertised_tool(&requests, "read_file"));
        assert!(!advertised_tool(&requests, "grep"));
        let output = results(&requests[1]);
        assert_eq!(output.len(), 2, "{output:?}");
        assert!(output[0].contains("first row") && output[0].contains("second row"));
        assert!(output[1].contains("second row") && !output[1].contains("first row"));
        assert!(
            output.iter().all(|page| !page.contains("last row")),
            "{output:?}"
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 13:42 EST | Date: 2026-12-27
