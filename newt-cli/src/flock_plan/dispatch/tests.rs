use super::*;

pub(super) fn fixture(name: &str, endpoint: &str, slots: usize) -> PoolBackend {
    let config: BackendConfig = toml::from_str(&format!(
        r#"name = "{name}"
endpoint = "{endpoint}"
model = "fixture"
slots = {slots}
"#
    ))
    .unwrap();
    PoolBackend::from(&config)
}

#[tokio::test]
async fn cancelled_permit_owner_releases_its_slot_immediately() {
    use std::future::Future as _;
    use std::task::{Context, Poll, Waker};

    for slots in [1, 3] {
        let runtime = BackendRuntime::new(slots);
        // Model N pending inferences holding the real runtime's permits.
        let mut owners: Vec<_> = (0..slots)
            .map(|_| {
                Box::pin(async {
                    let _permit = runtime.acquire().await.unwrap();
                    std::future::pending::<()>().await;
                })
            })
            .collect();
        let mut queued = std::pin::pin!(runtime.acquire());
        let mut cx = Context::from_waker(Waker::noop());
        for owner in &mut owners {
            assert!(owner.as_mut().poll(&mut cx).is_pending());
        }
        assert!(
            queued.as_mut().poll(&mut cx).is_pending(),
            "N live owners must retain all N slots"
        );

        drop(owners.pop());
        assert!(
            matches!(queued.as_mut().poll(&mut cx), Poll::Ready(Ok(_))),
            "cancellation must release the slot before the very next poll"
        );
        assert_eq!(runtime.permits.available_permits(), 1);
        drop(owners);
        assert_eq!(runtime.permits.available_permits(), slots);
    }
}

struct MockDispatcher {
    fail: Vec<String>,
}
#[async_trait]
impl Dispatcher for MockDispatcher {
    async fn dispatch(
        &self,
        backend: &PoolBackend,
        model: &str,
        _req: ChatRequest,
    ) -> anyhow::Result<ChatReply> {
        if self.fail.iter().any(|f| f == &backend.name) {
            anyhow::bail!("simulated failure on {}", backend.name);
        }
        Ok(ChatReply {
            content: format!("served by {} ({model})", backend.name),
            model_id: model.to_string(),
            usage: None,
        })
    }
}

fn pool() -> BackendPool {
    BackendPool {
        backends: vec![
            fixture("first", "http://first.invalid", 1),
            fixture("second", "http://second.invalid", 1),
        ],
    }
}

/// #3584. Only a backend offering the plan model at the requested tier
/// may take over a failed request. Empty tier lists still match.
#[tokio::test]
async fn failover_keeps_the_requested_tier() {
    let mut p = pool();
    p.backends[0].tiers = vec![Tier::Fast];
    let dispatcher = MockDispatcher { fail: vec![] };
    let reply = p
        .run_role(&dispatcher, Tier::Complex, "fixture", ChatRequest::new())
        .await
        .unwrap();
    assert_eq!(reply.content, "served by second (fixture)");
    p.backends[1].tiers = vec![Tier::Fast];
    assert!(p
        .run_role(&dispatcher, Tier::Complex, "fixture", ChatRequest::new())
        .await
        .is_none());
}

#[tokio::test]
async fn run_role_fails_over_to_the_next_candidate() {
    let p = pool();
    let d = MockDispatcher {
        fail: vec!["first".into()],
    };
    let out = p
        .run_role(&d, Tier::Complex, "fixture", ChatRequest::new().user("hi"))
        .await
        .unwrap();
    assert_eq!(out.content, "served by second (fixture)");
}

#[tokio::test]
async fn run_role_none_when_all_fail() {
    let p = pool();
    let d = MockDispatcher {
        fail: vec!["first".into(), "second".into()],
    };
    let out = p
        .run_role(&d, Tier::Complex, "fixture", ChatRequest::new().user("hi"))
        .await;
    assert!(out.is_none());
}

#[tokio::test]
async fn run_role_none_when_no_backend_serves_the_model() {
    let p = pool();
    let d = MockDispatcher { fail: vec![] };
    let out = p
        .run_role(
            &d,
            Tier::Complex,
            "devstral-small-2:24b",
            ChatRequest::new().user("hi"),
        )
        .await;
    assert!(
        out.is_none(),
        "no backend has devstral → no dispatch, no pick"
    );
}

/// A dispatch that never returns — models a hung/stalled generation (#695).
struct HangingDispatcher;
#[async_trait]
impl Dispatcher for HangingDispatcher {
    async fn dispatch(
        &self,
        _backend: &PoolBackend,
        _model: &str,
        _req: ChatRequest,
    ) -> anyhow::Result<ChatReply> {
        tokio::time::sleep(std::time::Duration::from_secs(99_999)).await;
        unreachable!("a hung dispatch must be cancelled by the role timeout")
    }
}

#[tokio::test]
async fn run_role_times_out_a_hung_dispatch_and_fails_over_to_none() {
    // #695: a stalled generation must not block plan authoring. Every candidate
    // times out (short bound) => None, instead of blocking forever.
    let p = pool();
    let out = p
        .run_role_with_timeout(
            &HangingDispatcher,
            Tier::Complex,
            "fixture",
            ChatRequest::new().user("hi"),
            std::time::Duration::from_millis(10),
        )
        .await;
    assert!(out.is_none(), "a hung dispatch must time out and fail over");
}

#[tokio::test]
async fn local_dispatcher_is_a_trait_object() {
    // The reuse strategy compiles + is the `&dyn Dispatcher` the loop will hold.
    let _d: &dyn Dispatcher = &LocalDispatcher;
}

#[test]
fn pool_backend_uses_the_resolved_provider_key() {
    let secret = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(secret.path(), "synthetic").unwrap();
    let mut config: BackendConfig = toml::from_str(
        r#"name = "hosted"
kind = "openai"
endpoint = "https://model.invalid"
model = "fixture"
"#,
    )
    .unwrap();
    assert!(PoolBackend::from(&config).api_key.is_none());
    config.api_key_file = Some(secret.path().to_string_lossy().into_owned());
    let hosted = PoolBackend::from(&config);
    assert_eq!(hosted.api_key.as_deref(), Some("synthetic"));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 20:39 EST | Date: 2026-12-28
