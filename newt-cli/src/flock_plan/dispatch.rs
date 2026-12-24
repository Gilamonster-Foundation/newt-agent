//! Dispatch plan authoring to a configured model, in configuration order.
//! A correction round reuses the same clients and per-endpoint limits.

use async_trait::async_trait;
use newt_core::{BackendConfig, BackendKind};
use newt_inference::local::{LocalOllamaBackend, LocalVllmBackend};
use newt_inference::{ChatReply, ChatRequest, InferenceBackend};
use newt_router::Tier;

#[derive(Clone)]
pub(super) struct PoolBackend {
    name: String,
    endpoint: String,
    kind: BackendKind,
    model: Option<String>,
    tiers: Vec<Tier>,
    api_key: Option<String>,
    #[cfg(feature = "embedded")]
    model_path: Option<String>,
    runtime: BackendRuntime,
}

impl From<&BackendConfig> for PoolBackend {
    fn from(config: &BackendConfig) -> Self {
        Self {
            name: config.name.clone(),
            endpoint: config.endpoint.clone(),
            kind: config.kind.unwrap_or(BackendKind::Ollama),
            model: config.effective_model().map(str::to_owned),
            tiers: config.tiers.clone(),
            api_key: config.resolve_api_key().filter(|k| !k.is_empty()),
            #[cfg(feature = "embedded")]
            model_path: config.model_path.clone().filter(|path| !path.is_empty()),
            runtime: BackendRuntime::new(config.slots.get()),
        }
    }
}

impl PoolBackend {
    fn serves(&self, tier: Tier, model: &str) -> bool {
        // INERT-CODE-RATCHET: F15 WIRE: empty backend tiers are the default and match every requested tier.
        self.model.as_deref() == Some(model)
            && (self.tiers.is_empty() || self.tiers.contains(&tier))
    }
}

#[derive(Debug, Clone)]
struct BackendRuntime {
    client: reqwest::Client,
    permits: std::sync::Arc<tokio::sync::Semaphore>,
}

impl BackendRuntime {
    fn new(slots: usize) -> Self {
        assert!(slots > 0, "backend slots must be greater than zero");
        Self {
            client: reqwest::Client::new(),
            permits: std::sync::Arc::new(tokio::sync::Semaphore::new(slots)),
        }
    }

    async fn acquire(&self) -> anyhow::Result<tokio::sync::SemaphorePermit<'_>> {
        self.permits
            .acquire()
            .await
            .map_err(|_| anyhow::anyhow!("backend concurrency semaphore was closed"))
    }
}

#[async_trait]
pub(super) trait Dispatcher: Send + Sync {
    /// Run `req` against `backend` using `model`, returning the reply (or an error,
    /// which the pool's failover treats as "try the next candidate").
    async fn dispatch(
        &self,
        backend: &PoolBackend,
        model: &str,
        req: ChatRequest,
    ) -> anyhow::Result<ChatReply>;
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct LocalDispatcher;

#[async_trait]
impl Dispatcher for LocalDispatcher {
    async fn dispatch(
        &self,
        backend: &PoolBackend,
        model: &str,
        req: ChatRequest,
    ) -> anyhow::Result<ChatReply> {
        // RAII is load-bearing here: success, transport errors, and cancellation
        // by the caller's timeout all drop the permit and unblock the endpoint.
        let _permit = backend.runtime.acquire().await?;
        let client = backend.runtime.client.clone();
        match backend.kind {
            BackendKind::Ollama => {
                LocalOllamaBackend::new(backend.endpoint.clone(), model)
                    .with_client(client)
                    // Ollama Cloud bearer; LAN backends carry no key.
                    .with_api_key(backend.api_key.clone())
                    .complete(req)
                    .await
            }
            BackendKind::Openai => {
                LocalVllmBackend::new(backend.endpoint.clone(), model)
                    .with_client(client)
                    .with_api_key(backend.api_key.clone())
                    .complete(req)
                    .await
            }
            BackendKind::Anthropic => {
                newt_inference::AnthropicBackend::new(backend.endpoint.clone(), model)
                    .with_client(client)
                    .with_api_key(backend.api_key.clone())
                    .complete(req)
                    .await
            }
            // The in-process embedded backend (#639): a first-class backend that
            // loads a local GGUF (no endpoint) and runs candle. Behind the
            // `embedded` feature so the lean/headless build never pulls candle.
            BackendKind::Embedded => {
                #[cfg(feature = "embedded")]
                {
                    let path = backend.model_path.as_deref().ok_or_else(|| {
                        anyhow::anyhow!(
                            "embedded backend '{}' needs a model_path (the local GGUF file)",
                            backend.name
                        )
                    })?;
                    newt_inference::embedded::EmbeddedBackend::new(model, path)?
                        .complete(req)
                        .await
                }
                #[cfg(not(feature = "embedded"))]
                {
                    let _ = req;
                    anyhow::bail!(
                        "backend '{}' is kind=embedded, but this build lacks the `embedded` \
                         feature — rebuild with --features embedded (or use an ollama/openai backend)",
                        backend.name
                    )
                }
            }
        }
    }
}

/// Bound each attempt, including a stalled streaming response (#695).
fn role_dispatch_timeout() -> std::time::Duration {
    let secs = std::env::var("NEWT_ROLE_TIMEOUT_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|s| *s > 0)
        .unwrap_or(600);
    std::time::Duration::from_secs(secs)
}

pub(super) struct BackendPool {
    backends: Vec<PoolBackend>,
}

impl BackendPool {
    pub(super) fn from_configs(configs: &[BackendConfig]) -> Self {
        Self {
            backends: configs.iter().map(PoolBackend::from).collect(),
        }
    }

    /// Restrict failover to the requested model and tier. A different model
    /// would silently change the operator's choice for plan authoring.
    pub(super) async fn run_role(
        &self,
        dispatcher: &dyn Dispatcher,
        tier: Tier,
        model: &str,
        req: ChatRequest,
    ) -> Option<ChatReply> {
        self.run_role_with_timeout(dispatcher, tier, model, req, role_dispatch_timeout())
            .await
    }

    async fn run_role_with_timeout(
        &self,
        dispatcher: &dyn Dispatcher,
        tier: Tier,
        model: &str,
        req: ChatRequest,
        bound: std::time::Duration,
    ) -> Option<ChatReply> {
        for backend in self.backends.iter().filter(|b| b.serves(tier, model)) {
            let attempt = dispatcher.dispatch(backend, model, req.clone());
            if let Ok(Ok(reply)) = tokio::time::timeout(bound, attempt).await {
                return Some(reply);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod backend_concurrency;

// Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 17:33 EST | Date: 2026-12-23
