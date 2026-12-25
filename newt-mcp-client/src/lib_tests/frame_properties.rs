//! #3831. Only the matching response can finish the outstanding request.

use super::{json, McpConnection, MockTransport, Value};
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

fn frames() -> impl Strategy<Value = (Vec<String>, bool, String)> {
    (
        prop::collection::vec(
            prop_oneof![
                Just("{".to_owned()),
                Just("".into()),
                "[a-z]{1,30}"
                    .prop_map(|method| json!({"jsonrpc":"2.0","method":method}).to_string()),
                (2u64..u64::MAX)
                    .prop_map(|id| json!({"jsonrpc":"2.0","id":id,"result":"other"}).to_string()),
                any::<String>()
                    .prop_map(|s| json!({"jsonrpc":"2.0","id":s,"result":"string"}).to_string()),
            ],
            0..12,
        ),
        any::<bool>(),
        any::<String>(),
    )
}

fn read(mut lines: Vec<String>, matching: bool, value: &str) -> Option<Value> {
    if matching {
        lines.push(json!({"jsonrpc":"2.0","id":1,"result":value}).to_string());
    }
    let transport = MockTransport {
        responses: lines.into(),
        protocol_version: None,
    };
    let mut client = McpConnection::new(transport);
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(client.request("test", json!({})))
        .ok()
}

proptest! {
    #[test]
    fn mcp_frames_only_deliver_the_requested_result((lines, matching, value) in frames()) {
        prop_assert_eq!(read(lines, matching, &value), matching.then_some(Value::String(value)));
    }
}

#[test]
fn frames_reach_both_a_reply_and_end_of_stream() {
    let mut runner = TestRunner::deterministic();
    let mut outcomes = [false; 2];
    for _ in 0..64 {
        let (lines, matching, value) = frames().new_tree(&mut runner).unwrap().current();
        outcomes[usize::from(read(lines, matching, &value).is_some())] = true;
    }
    assert_eq!(outcomes, [true; 2]);
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:48 EST | Date: 2026-12-25
