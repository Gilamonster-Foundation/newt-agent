//! Shared HTTP retry/backoff for inference backends.
//!
//! Lived in `newt-inference` until Step 9.7 moved it here so the relocated
//! agentic loop ([`crate::agentic`]) can share it without creating a
//! `newt-inference` ⇄ `newt-core` dependency cycle; `newt_inference::retry`
//! re-exports this module, so all existing import paths still work.
//!
//! Both `LocalOllamaBackend` and `LocalVllmBackend` (in `newt-inference`)
//! drive their single `try_complete` attempt through [`with_backoff`], so the
//! retry policy and the error-classification rules live in exactly one place.
//!
//! ## Why this exists
//!
//! Hosted OpenAI-compatible endpoints (e.g. NVIDIA's inference API) fail
//! *intermittently* — transient connection resets and `429 Too Many Requests`
//! under load. The previous per-backend loops only retried connection errors
//! and `5xx`, so a `429` surfaced as a hard error, and the fixed
//! `[250, 500, 1000]ms` schedule gave up after ~1.75s. [`RetryPolicy`] widens
//! both: `408`/`429` are retryable, and the backoff is true exponential with a
//! configurable ceiling and jitter.

use std::future::Future;
use std::time::Duration;

/// Whether a failed attempt is worth retrying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retryability {
    /// Transient — retrying may succeed (connection failure, timeout, `408`,
    /// `429`, or any `5xx`).
    Retry,
    /// A response's `id` or `model` changed mid-stream (#2334). A fresh attempt
    /// may be clean, but each one re-buys a whole generation: one per dispatch.
    RetryOnce,
    /// The server rejected the context. Only a smaller projection may be
    /// dispatched; the unchanged-request backoff loop must return this error.
    ContextExceeded,
    /// Permanent for this request — retrying will not help (other `4xx`, or a
    /// malformed success body).
    Fatal,
}

/// Classify a backend error by its message.
///
/// Backends produce two error shapes that this inspects:
/// - transport/timeout: `"<backend> request failed: <source>"`
/// - HTTP status:        `"<backend> returned <code>: <body>"`
///
/// Anything else (e.g. a JSON decode error on a `200`) is [`Retryability::Fatal`].
pub fn classify(err: &anyhow::Error) -> Retryability {
    // Server evidence wins over a later transport failure or retryable HTTP
    // status, including when the body is wrapped in an anyhow context.
    if err
        .chain()
        .any(|cause| crate::agentic::cw_overflow::is_context_overflow(&cause.to_string()))
    {
        return Retryability::ContextExceeded;
    }
    if crate::agentic::openai_sse::changed_identity(err).is_some() {
        return Retryability::RetryOnce;
    }
    let msg = err.to_string();

    // Transport-level failure from reqwest (connection refused, reset, DNS,
    // or a client timeout), without observed context-overflow evidence.
    if msg.contains("request failed") {
        return Retryability::Retry;
    }

    // HTTP status surfaced as "<backend> returned <code>: <body>".
    if let Some(code) = status_code_in(&msg) {
        if is_retryable_status(code) {
            return Retryability::Retry;
        }
        return Retryability::Fatal;
    }

    Retryability::Fatal
}

/// `408 Request Timeout`, `429 Too Many Requests`, and every `5xx` are
/// retryable; all other statuses are not.
fn is_retryable_status(code: u16) -> bool {
    code == 408 || code == 429 || (500..600).contains(&code)
}

/// Did the backend refuse the request: an error [`classify`] calls
/// [`Retryability::Fatal`] that carries a client-error status, because the same
/// request gets the same answer? A `404` for a model the backend does not
/// serve, a `401`, a `400`. A transient status, a failed connection, a context
/// overflow and a reply that could not be read are no refusal.
pub fn is_refusal(msg: &str) -> bool {
    classify(&anyhow::Error::msg(msg.to_owned())) == Retryability::Fatal
        && status_code_in(msg).is_some_and(|code| (400..500).contains(&code))
}

/// Pull the HTTP status out of an error message a backend formatted.
///
/// Recognised shapes, each with the status IMMEDIATELY after its marker:
/// - `"<backend> returned <status> …"`: local backends (vLLM, Ollama native)
///   and the probes;
/// - `"inference endpoint <status> …"`: hosted OpenAI-compatible endpoints
///   (NVIDIA inference API, LiteLLM proxies, etc.);
/// - `"Ollama <status> …"` at the START of the message: the Ollama loop's
///   probe, final summary, and warm-up (#2313).
///
/// A status is three digits followed by `:`, the end of the message, or that
/// code's canonical reason phrase (`StatusCode` displays `"503 Service
/// Unavailable"`), so a count in prose (`returned 500 bytes`, `context 500
/// tokens`) is never read as a status.
pub(crate) fn status_code_in(msg: &str) -> Option<u16> {
    const MARKERS: &[&str] = &["returned ", "inference endpoint "];
    const LEADING: &[&str] = &["Ollama "];
    MARKERS
        .iter()
        .flat_map(|marker| {
            msg.match_indices(marker)
                .map(move |(at, _)| &msg[at + marker.len()..])
        })
        .chain(LEADING.iter().filter_map(|prefix| msg.strip_prefix(prefix)))
        .find_map(status_at)
}

/// The status at the very start of `text`, per [`status_code_in`]'s rule.
fn status_at(text: &str) -> Option<u16> {
    let digits = text
        .get(..3)
        .filter(|d| d.bytes().all(|b| b.is_ascii_digit()))?;
    let status = reqwest::StatusCode::from_bytes(digits.as_bytes()).ok()?;
    let rest = &text[3..];
    let named = match status.canonical_reason() {
        Some(reason) => rest
            .strip_prefix(' ')
            .is_some_and(|r| r.starts_with(reason)),
        None => rest.starts_with(' '),
    };
    (rest.is_empty() || rest.starts_with(':') || named).then_some(status.as_u16())
}

/// Absolute deadline carried alongside the original dispatch error. Reading the
/// headers before consuming the body preserves the existing retry diagnostic.
pub(crate) fn response_status(
    response: &reqwest::Response,
) -> (u16, Option<std::time::SystemTime>) {
    let status = response.status().as_u16();
    (
        status,
        (status == 429)
            .then(|| quota_reset(response.headers(), std::time::SystemTime::now()))
            .flatten(),
    )
}

fn quota_reset(
    headers: &reqwest::header::HeaderMap,
    now: std::time::SystemTime,
) -> Option<std::time::SystemTime> {
    use std::time::{Duration, UNIX_EPOCH};
    const MAX_HOLD: Duration = Duration::from_secs(24 * 60 * 60);
    let retry = headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.parse::<u64>()
                .ok()
                .and_then(|seconds| now.checked_add(Duration::from_secs(seconds).min(MAX_HOLD)))
                .or_else(|| httpdate::parse_http_date(s).ok())
        });
    let reset = headers
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .and_then(|epoch| {
            UNIX_EPOCH.checked_add(if epoch >= 1_000_000_000_000 {
                Duration::from_millis(epoch)
            } else {
                Duration::from_secs(epoch)
            })
        });
    retry
        .into_iter()
        .chain(reset)
        .filter(|time| *time > now)
        .max()
        .map(|time| {
            now.checked_add(MAX_HOLD)
                .map_or(time, |limit| time.min(limit))
        })
}

/// A single turn traverses only its original backend's operator-declared list.
pub struct FallbackChain<'a> {
    remaining: std::slice::Iter<'a, String>,
    original: Option<anyhow::Error>,
    skipped: Vec<&'a str>,
    pub reset_at: Option<std::time::SystemTime>,
}

impl<'a> FallbackChain<'a> {
    pub fn new(primary: Option<&'a crate::BackendConfig>, active: &str) -> Self {
        let chain = primary
            .filter(|b| b.fallback_policy == crate::config::FallbackPolicy::Fallback)
            .map(|b| b.fallback.as_slice())
            .unwrap_or_default();
        let start = chain
            .iter()
            .position(|name| name == active)
            .map_or(0, |i| i + 1);
        Self {
            remaining: chain[start..].iter(),
            original: None,
            skipped: Vec::new(),
            reset_at: None,
        }
    }

    pub fn enabled(&self) -> bool {
        self.remaining.len() != 0 || self.original.is_some()
    }

    /// Check the effective pin before any contact with the next candidate.
    pub fn advance(
        &mut self,
        error: anyhow::Error,
        pinned: bool,
        endpoint: &str,
        presets: &[crate::provider_preset::ProviderPreset],
    ) -> anyhow::Result<(&'a str, String)> {
        self.select(error, || pinned, endpoint, presets, Some)
    }

    /// Classify a dispatch failure once. An unavailable candidate consumes its
    /// slot without becoming a dispatch error. Recheck the pin before each probe.
    pub fn select<T>(
        &mut self,
        error: anyhow::Error,
        mut pinned: impl FnMut() -> bool,
        endpoint: &str,
        presets: &[crate::provider_preset::ProviderPreset],
        mut choose: impl FnMut(&'a str) -> Option<T>,
    ) -> anyhow::Result<(T, String)> {
        let details = error
            .downcast_ref::<crate::agentic::observability::DispatchError>()
            .and_then(|e| e.response_status);
        let status = details
            .map(|d| d.0)
            .or_else(|| status_code_in(&error.to_string()));
        if classify(&error) != Retryability::Retry
            || status.is_some_and(|s| (400..500).contains(&s) && !is_retryable_status(s))
        {
            return Err(error);
        }
        let reason = match status {
            Some(429)
                if crate::provider_preset::billing_refusal(
                    presets,
                    endpoint,
                    &error.to_string(),
                )
                .is_some() =>
            {
                "out of credit (HTTP 429)".to_owned()
            }
            Some(code) => format!("HTTP {code} after retries"),
            None if crate::agentic::observability::error_class(&error)
                == Some(crate::agentic::observability::ErrorClass::Timeout) =>
            {
                "request timed out after retries".into()
            }
            None => "connection failed after retries".into(),
        };
        self.reset_at = self.reset_at.max(details.and_then(|d| d.1));
        for name in self.remaining.by_ref() {
            if pinned() {
                return Err(
                    error.context("backend failover refused because this session is pinned")
                );
            }
            if let Some(selected) = choose(name) {
                self.original.get_or_insert(error);
                return Ok((selected, reason));
            }
            self.skipped.push(name);
        }
        let original = self.original.take().unwrap_or(error);
        if self.skipped.is_empty() {
            return Err(original);
        }
        let summary = format!(
            "{original} (skipped fallback backends: {})",
            self.skipped.join(", ")
        );
        Err(original.context(summary))
    }
}

/// Read an HTTP body while retaining bytes observed before any read failure.
/// Callers must inspect the error as well as the body: a server may report a
/// capacity rejection and then disconnect before completing its HTTP frame.
pub async fn read_response_bytes(response: reqwest::Response) -> (Vec<u8>, Option<reqwest::Error>) {
    let mut bytes = Vec::new();
    let error = read_response_bytes_into(response, &mut bytes).await;
    (bytes, error)
}

#[cfg(test)]
tokio::task_local! {
    /// Test synchronization after client consumption, never after a server write.
    pub(crate) static RESPONSE_BYTES_READ: std::sync::Arc<std::sync::atomic::AtomicUsize>;
}

/// Append observed body bytes to caller-owned storage. Keeping the buffer
/// outside this future preserves evidence when a host deadline cancels the
/// read; dropping the future still releases the in-flight HTTP response.
pub async fn read_response_bytes_into(
    response: reqwest::Response,
    bytes: &mut Vec<u8>,
) -> Option<reqwest::Error> {
    read_response_bytes_into_checked(response, bytes, |_| Ok(()))
        .await
        .expect("unconditional byte observer cannot fail")
}

pub(crate) async fn read_response_bytes_into_checked(
    mut response: reqwest::Response,
    bytes: &mut Vec<u8>,
    mut observe: impl FnMut(&[u8]) -> anyhow::Result<()>,
) -> anyhow::Result<Option<reqwest::Error>> {
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                bytes.extend_from_slice(&chunk);
                observe(&chunk)?;
                #[cfg(test)]
                let _ = RESPONSE_BYTES_READ.try_with(|count| {
                    count.fetch_add(chunk.len(), std::sync::atomic::Ordering::SeqCst);
                });
            }
            Ok(None) => return Ok(None),
            Err(error) => return Ok(Some(error)),
        }
    }
}

/// Exponential-backoff retry policy.
///
/// `delay(attempt) = min(max, base * 2^(attempt-1))`, optionally spread with
/// equal jitter (half fixed, half random) to avoid synchronized retries when
/// several agents hammer the same hosted endpoint.
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    /// Number of retries *after* the first attempt. `0` disables retrying.
    pub max_retries: u32,
    /// Base delay before the first retry.
    pub base: Duration,
    /// Ceiling for any single backoff delay.
    pub max: Duration,
    /// Whether to apply equal jitter to each delay.
    pub jitter: bool,
}

impl Default for RetryPolicy {
    /// Production default: 4 retries (5 attempts total), 500 ms base doubling
    /// to an 8 s ceiling, with jitter — roughly 15 s of resilience against a
    /// flaky hosted endpoint.
    fn default() -> Self {
        Self {
            max_retries: 4,
            base: Duration::from_millis(500),
            max: Duration::from_secs(8),
            jitter: true,
        }
    }
}

impl RetryPolicy {
    /// Build from environment variables, falling back to [`RetryPolicy::default`].
    ///
    /// Variables (all optional, unset/invalid values are silently ignored):
    /// - `NEWT_HTTP_MAX_RETRIES` — retry count after the first attempt
    /// - `NEWT_HTTP_BACKOFF_BASE_MS` — base delay in milliseconds
    /// - `NEWT_HTTP_BACKOFF_MAX_MS` — ceiling delay in milliseconds
    /// - `NEWT_HTTP_JITTER` — `0`/`false`/`off` disables jitter
    pub fn from_env() -> Self {
        Self::from_env_or(Self::default())
    }

    /// Like [`from_env`](Self::from_env) but starts from `base` instead of
    /// [`Default`]. Use this when a caller has different default thresholds
    /// from the crate default but still wants the env vars to override them.
    pub fn from_env_or(mut base: Self) -> Self {
        if let Some(n) = env_parse::<u32>("NEWT_HTTP_MAX_RETRIES") {
            base.max_retries = n;
        }
        if let Some(ms) = env_parse::<u64>("NEWT_HTTP_BACKOFF_BASE_MS") {
            base.base = Duration::from_millis(ms);
        }
        if let Some(ms) = env_parse::<u64>("NEWT_HTTP_BACKOFF_MAX_MS") {
            base.max = Duration::from_millis(ms);
        }
        if let Ok(v) = std::env::var("NEWT_HTTP_JITTER") {
            base.jitter = !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off"
            );
        }
        base
    }

    /// A policy tuned for slow, home-lab local inference endpoints (e.g. a DGX
    /// that can drop for 30–60 s under load). More patient than the default
    /// hosted-API policy:
    /// - 6 retries (7 attempts total)
    /// - 2 s base doubling to a 30 s ceiling, with jitter
    /// - Total resilience window: ~90 s
    ///
    /// Env-var overrides (`NEWT_HTTP_MAX_RETRIES` etc.) still apply.
    pub fn for_local_inference() -> Self {
        Self::from_env_or(Self {
            max_retries: 6,
            base: Duration::from_secs(2),
            max: Duration::from_secs(30),
            jitter: true,
        })
    }

    /// A bounded policy for paid / hosted inference endpoints.
    ///
    /// A hosted request can consume the full configured inference bound before
    /// it fails. Reusing the seven-attempt local policy therefore turns a
    /// 120-second bound into roughly fifteen minutes of duplicate requests.
    /// One retry still absorbs a transient edge failure without creating that
    /// retry storm. Environment overrides remain authoritative.
    pub fn for_hosted_inference() -> Self {
        Self::from_env_or(Self::hosted_inference_defaults())
    }

    /// Pure hosted defaults, split from environment resolution so tests never
    /// depend on or race an operator's legitimate `NEWT_HTTP_*` overrides.
    fn hosted_inference_defaults() -> Self {
        Self {
            max_retries: 1,
            base: Duration::from_millis(500),
            max: Duration::from_secs(8),
            jitter: true,
        }
    }

    /// A zero-delay policy with `max_retries` retries — for tests that want to
    /// exercise the retry loop without sleeping.
    pub fn immediate(max_retries: u32) -> Self {
        Self {
            max_retries,
            base: Duration::ZERO,
            max: Duration::ZERO,
            jitter: false,
        }
    }

    /// Delay before the `attempt`-th retry (`attempt` is 1-based: `1` is the
    /// first retry). Deterministic when `jitter` is false.
    pub fn delay_for(&self, attempt: u32) -> Duration {
        let capped_ms = self.base_delay_ms(attempt);
        if !self.jitter || capped_ms == 0 {
            return Duration::from_millis(capped_ms);
        }
        // Equal jitter: keep half fixed, randomize the other half. This never
        // collapses to ~0 (unlike full jitter), so backoff still grows.
        let half = capped_ms / 2;
        let span = capped_ms - half; // == ceil(capped/2)
        Duration::from_millis(half + jitter_u64() % (span + 1))
    }

    /// The deterministic (pre-jitter) capped exponential delay in ms.
    fn base_delay_ms(&self, attempt: u32) -> u64 {
        let shift = attempt.saturating_sub(1).min(31);
        let factor = 1u64 << shift;
        let raw = (self.base.as_millis() as u64).saturating_mul(factor);
        raw.min(self.max.as_millis() as u64)
    }
}

/// Like [`with_backoff_notify`], but also supplies the failed attempt's error
/// to the callback so callers can render typed diagnostics.
pub async fn with_backoff_notify_error<T, F, Fut, N>(
    policy: &RetryPolicy,
    mut op: F,
    mut on_retry: N,
) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
    N: FnMut(u32, Duration, &anyhow::Error),
{
    let mut retries = 0u32;
    let mut identity_retried = false;
    loop {
        match op().await {
            Ok(value) => return Ok(value),
            Err(err) => {
                let class = classify(&err);
                let retryable = match class {
                    Retryability::Retry => true,
                    Retryability::RetryOnce => !std::mem::replace(&mut identity_retried, true),
                    Retryability::ContextExceeded | Retryability::Fatal => false,
                };
                if !retryable || retries >= policy.max_retries {
                    if class == Retryability::RetryOnce {
                        tracing::warn!(
                            attempt = retries + 1,
                            error = %err,
                            "stream identity recovery exhausted"
                        );
                    }
                    return Err(err);
                }
                retries += 1;
                let delay = policy.delay_for(retries);
                on_retry(retries, delay, &err);
                tracing::warn!(
                    attempt = retries,
                    delay_ms = delay.as_millis() as u64,
                    error = %err,
                    "retrying inference request"
                );
                tokio::time::sleep(delay).await;
            }
        }
    }
}

/// Drive a fallible async operation under `policy`, calling `on_retry` before
/// each sleep so the caller can log or display a retry indicator.
///
/// `on_retry(attempt, delay)` is called synchronously before sleeping:
/// `attempt` is 1-based (1 = first retry), `delay` is the sleep duration.
///
/// Calls `op` until it succeeds, the error is not [`Retryability::Retry`] (or a
/// second [`Retryability::RetryOnce`]), or
/// `policy.max_retries` is exhausted. On exhaustion the *last* error is
/// returned.
pub async fn with_backoff_notify<T, F, Fut, N>(
    policy: &RetryPolicy,
    op: F,
    mut on_retry: N,
) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
    N: FnMut(u32, Duration),
{
    with_backoff_notify_error(policy, op, |attempt, delay, _| {
        on_retry(attempt, delay);
    })
    .await
}

/// Drive a fallible async operation under `policy`.
///
/// Convenience wrapper around [`with_backoff_notify`] with a no-op callback.
/// Calls `op` until it succeeds, the error is not [`Retryability::Retry`] (or a
/// second [`Retryability::RetryOnce`]), or
/// `policy.max_retries` is exhausted — sleeping `policy.delay_for(attempt)`
/// between attempts. On exhaustion the *last* error is returned (so the caller
/// still sees e.g. the final `503`).
pub async fn with_backoff<T, F, Fut>(policy: &RetryPolicy, op: F) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
{
    with_backoff_notify(policy, op, |_, _| {}).await
}

/// Parse an environment variable, returning `None` if unset or unparseable.
fn env_parse<T: std::str::FromStr>(key: &str) -> Option<T> {
    std::env::var(key).ok()?.trim().parse().ok()
}

/// Cheap, dependency-free jitter source. Not cryptographic — it only needs to
/// de-correlate retry timing across attempts and processes. Seeded once from
/// the wall clock (entropy only, never used as a coordination primitive),
/// then advanced by a SplitMix64 step + xorshift per call.
fn jitter_u64() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static STATE: AtomicU64 = AtomicU64::new(0);
    // One-time seed from the clock's sub-second noise. Concurrent first-callers
    // may both seed; that's harmless — any nonzero start works.
    if STATE.load(Ordering::Relaxed) == 0 {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64)
            .unwrap_or(0)
            ^ 0x9E37_79B9_7F4A_7C15;
        STATE.store(seed | 1, Ordering::Relaxed);
    }
    let mut x = STATE.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    // The HTTP-loop fixtures write these variables under anthropic_loop_env.
    // Default-policy readers join that lane and restore any host overrides.
    fn without_retry_overrides() -> Vec<crate::agentic::TestEnvGuard> {
        [
            "NEWT_HTTP_MAX_RETRIES",
            "NEWT_HTTP_BACKOFF_BASE_MS",
            "NEWT_HTTP_BACKOFF_MAX_MS",
            "NEWT_HTTP_JITTER",
        ]
        .into_iter()
        .map(crate::agentic::TestEnvGuard::unset)
        .collect()
    }

    fn err(msg: &str) -> anyhow::Error {
        anyhow::anyhow!("{msg}")
    }

    #[test]
    fn classify_transport_failure_is_retry() {
        assert_eq!(
            classify(&err("vLLM request failed: error sending request for url")),
            Retryability::Retry
        );
        assert_eq!(
            classify(&err("Ollama request failed: connection refused")),
            Retryability::Retry
        );
    }

    #[test]
    fn classify_429_and_408_and_5xx_are_retry() {
        // The core regression: 429 must be retryable.
        assert_eq!(
            classify(&err("vLLM returned 429 Too Many Requests: slow down")),
            Retryability::Retry
        );
        assert_eq!(
            classify(&err("vLLM returned 408 Request Timeout:")),
            Retryability::Retry
        );
        assert_eq!(
            classify(&err("Ollama returned 503 Service Unavailable: down")),
            Retryability::Retry
        );
        assert_eq!(
            classify(&err("vLLM returned 500 Internal Server Error: boom")),
            Retryability::Retry
        );
    }

    #[test]
    fn classify_other_4xx_is_fatal() {
        assert_eq!(
            classify(&err("vLLM returned 400 Bad Request: nope")),
            Retryability::Fatal
        );
        assert_eq!(
            classify(&err("vLLM returned 404 Not Found:")),
            Retryability::Fatal
        );
    }

    #[test]
    fn classify_unknown_shape_is_fatal() {
        assert_eq!(
            classify(&err("error decoding response body: expected value")),
            Retryability::Fatal
        );
    }

    /// #3370: fatal to this request is not a refusal. Only a client-error
    /// status the backend would give again is.
    #[test]
    fn a_refusal_is_a_client_error_status_and_nothing_else() {
        assert!(!is_refusal("error decoding response body: expected value"));
        assert!(!is_refusal("vLLM returned 200 OK: no choices"));
        assert!(!is_refusal("vLLM request failed: connection refused"));
        // A status in a shape `status_code_in` does not read is none.
        assert!(!is_refusal("Ollama response error: 404 model not found"));
        // A 400 that says the context was exceeded is classify's to recover.
        let overflow = "inference endpoint 400: litellm.ContextWindowExceededError: prompt is too long: 9000 tokens > 8192 maximum";
        assert_eq!(classify(&err(overflow)), Retryability::ContextExceeded);
        assert!(!is_refusal(overflow));
    }

    #[test]
    fn status_code_parsing() {
        assert_eq!(
            status_code_in("vLLM returned 503 Service Unavailable: x"),
            Some(503)
        );
        assert_eq!(status_code_in("Ollama returned 429: y"), Some(429));
        assert_eq!(status_code_in("no status here"), None);
    }

    /// #2313: the Ollama loop's probe and warm-up format a failed status as
    /// `Ollama <status>` (no `returned`), so a 5xx from Ollama was Fatal and
    /// never retried. Twins: its 4xx stays Fatal, and a number in prose is not a
    /// status, in any recognised shape.
    #[test]
    fn classify_recognises_the_ollama_status_form_and_not_numbers_in_prose() {
        assert_eq!(
            classify(&err(
                "Ollama 500 Internal Server Error: model runner crashed"
            )),
            Retryability::Retry
        );
        assert_eq!(
            classify(&err("Ollama 503 Service Unavailable")),
            Retryability::Retry
        );
        assert_eq!(
            classify(&err("Ollama 400 Bad Request: invalid options")),
            Retryability::Fatal
        );
        for prose in [
            "context 500 tokens exceeded the budget",
            "the tool returned 500 bytes",
            "Ollama response error: 500 layers failed to load",
        ] {
            assert_eq!(status_code_in(prose), None, "{prose}");
            assert_eq!(classify(&err(prose)), Retryability::Fatal, "{prose}");
        }
    }

    /// Every production shape that reaches the classifier, built with its
    /// producer's own format string (the OpenAI stream shape through the real
    /// decoder), keeps 5xx and 429 retryable and other 4xx fatal. A future
    /// tightening of [`status_code_in`] that drops a real producer fails here.
    #[test]
    fn every_production_status_format_still_classifies() {
        use reqwest::StatusCode;
        for (status, expected) in [
            (StatusCode::INTERNAL_SERVER_ERROR, Retryability::Retry),
            (StatusCode::SERVICE_UNAVAILABLE, Retryability::Retry),
            (StatusCode::TOO_MANY_REQUESTS, Retryability::Retry),
            (StatusCode::BAD_REQUEST, Retryability::Fatal),
            (StatusCode::NOT_FOUND, Retryability::Fatal),
        ] {
            // #3370: every producer's fatal status is a refusal, and no other.
            let refusal = expected == Retryability::Fatal;
            let code = status.as_u16();
            // The producers' own inputs: raw body bytes, and `resp.status()`.
            let (bytes, read_diagnostic) = (b"{\"error\":\"fixture\"}".to_vec(), "");
            let resp_status = || StatusCode::from_u16(code).expect("a real status");
            let endpoint = "http://embeddings.invalid";
            let messages = [
                // smart_harness::response_with_decoder, hosted/OpenAI loops.
                {
                    let prefix = "inference endpoint";
                    format!(
                        "{prefix} {status}: {}{read_diagnostic}",
                        String::from_utf8_lossy(&bytes),
                    )
                },
                // The same producer with the Ollama loop's prefix.
                {
                    let prefix = "Ollama";
                    format!(
                        "{prefix} {status}: {}{read_diagnostic}",
                        String::from_utf8_lossy(&bytes),
                    )
                },
                // warmup.rs.
                format!("Ollama {}", resp_status()),
                // semantic.rs.
                format!("embeddings endpoint {endpoint} returned {}", resp_status()),
            ];
            for message in &messages {
                assert_eq!(classify(&err(message)), expected, "{message}");
                assert_eq!(is_refusal(message), refusal, "{message}");
            }
            // openai_sse_response::provider_error, reached through the decoder.
            let frame = serde_json::json!({"error": {"code": code, "message": "fixture"}});
            let stream = crate::agentic::openai_sse::decode_response(
                format!("data: {frame}\n\n").as_bytes(),
            )
            .unwrap_err();
            assert!(
                stream
                    .to_string()
                    .starts_with(&format!("OpenAI stream returned {code}:")),
                "{stream}"
            );
            assert_eq!(classify(&stream), expected, "{stream}");
            assert_eq!(is_refusal(&stream.to_string()), refusal, "{stream}");
        }
    }

    #[test]
    fn classify_inference_endpoint_5xx_is_retry() {
        // Regression: hosted endpoints format errors as "inference endpoint <code> …"
        // which previously fell through status_code_in and was classified Fatal.
        assert_eq!(
            classify(&err(
                r#"inference endpoint 500 Internal Server Error: {"error":{"message":"instance_id not found"}}"#
            )),
            Retryability::Retry
        );
        assert_eq!(
            classify(&err("inference endpoint 503 Service Unavailable: down")),
            Retryability::Retry
        );
        assert_eq!(
            classify(&err("inference endpoint 429 Too Many Requests: slow")),
            Retryability::Retry
        );
    }

    #[test]
    fn status_code_parsing_inference_endpoint_format() {
        assert_eq!(
            status_code_in("inference endpoint 500 Internal Server Error: body"),
            Some(500)
        );
        assert_eq!(
            status_code_in("inference endpoint 429 Too Many Requests: body"),
            Some(429)
        );
        assert_eq!(
            status_code_in("inference endpoint 400 Bad Request: body"),
            Some(400)
        );
    }

    #[test]
    fn base_delay_is_exponential_and_capped() {
        let p = RetryPolicy {
            max_retries: 10,
            base: Duration::from_millis(500),
            max: Duration::from_secs(8),
            jitter: false,
        };
        assert_eq!(p.base_delay_ms(1), 500);
        assert_eq!(p.base_delay_ms(2), 1000);
        assert_eq!(p.base_delay_ms(3), 2000);
        assert_eq!(p.base_delay_ms(4), 4000);
        assert_eq!(p.base_delay_ms(5), 8000);
        // Capped at max thereafter.
        assert_eq!(p.base_delay_ms(6), 8000);
        assert_eq!(p.base_delay_ms(30), 8000);
    }

    #[test]
    fn delay_without_jitter_is_deterministic() {
        let p = RetryPolicy {
            jitter: false,
            ..RetryPolicy::default()
        };
        assert_eq!(p.delay_for(1), Duration::from_millis(500));
        assert_eq!(p.delay_for(2), Duration::from_millis(1000));
    }

    #[test]
    fn jittered_delay_stays_within_equal_jitter_band() {
        let p = RetryPolicy {
            max_retries: 4,
            base: Duration::from_millis(1000),
            max: Duration::from_secs(8),
            jitter: true,
        };
        // attempt 1 → capped 1000ms → band [500, 1000].
        for _ in 0..200 {
            let ms = p.delay_for(1).as_millis() as u64;
            assert!((500..=1000).contains(&ms), "delay {ms} outside [500,1000]");
        }
    }

    #[test]
    fn immediate_policy_never_sleeps() {
        let p = RetryPolicy::immediate(3);
        assert_eq!(p.max_retries, 3);
        assert_eq!(p.delay_for(1), Duration::ZERO);
        assert_eq!(p.delay_for(3), Duration::ZERO);
    }

    #[tokio::test]
    async fn with_backoff_succeeds_after_transient_failures() {
        let calls = Cell::new(0u32);
        let result: anyhow::Result<&str> = with_backoff(&RetryPolicy::immediate(5), || {
            let n = calls.get() + 1;
            calls.set(n);
            async move {
                if n < 3 {
                    Err(err("vLLM returned 429 Too Many Requests: slow"))
                } else {
                    Ok("ok")
                }
            }
        })
        .await;
        assert_eq!(result.unwrap(), "ok");
        assert_eq!(calls.get(), 3, "should have retried twice then succeeded");
    }

    #[tokio::test]
    async fn with_backoff_stops_on_fatal() {
        let calls = Cell::new(0u32);
        let result: anyhow::Result<&str> = with_backoff(&RetryPolicy::immediate(5), || {
            calls.set(calls.get() + 1);
            async move { Err(err("vLLM returned 400 Bad Request: nope")) }
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls.get(), 1, "fatal error must not retry");
    }

    #[tokio::test]
    async fn an_unreachable_primary_continues_on_the_configured_fallback() {
        let backend: crate::BackendConfig =
            toml::from_str("name='primary'\nfallback=['secondary']\nfallback_policy='fallback'")
                .unwrap();
        let mut calls = Vec::new();
        let mut send = |name: &str| {
            calls.push(name.to_owned());
            std::future::ready(if name == "secondary" {
                Ok("reply")
            } else {
                Err(anyhow::anyhow!("request failed: connection refused"))
            })
        };
        let mut chain = FallbackChain::new(Some(&backend), &backend.name);
        let mut current = backend.name.as_str();
        let result = loop {
            match with_backoff(&RetryPolicy::immediate(1), || send(current)).await {
                Ok(reply) => break Ok(reply),
                Err(error) => match chain.advance(error, false, "", &[]) {
                    Ok((next, _)) => current = next,
                    Err(error) => break Err(error),
                },
            }
        };
        assert_eq!(
            result.as_ref().ok(),
            Some(&"reply"),
            "{result:?}; calls={calls:?}"
        );
        assert_eq!(calls, ["primary", "primary", "secondary"]);
    }

    fn fallback_backend() -> crate::BackendConfig {
        toml::from_str("name='first'\nfallback=['second','third']\nfallback_policy='fallback'")
            .unwrap()
    }

    #[test]
    fn fallback_policy_controls_credit_refusal() {
        let mut backend = fallback_backend();
        let credit = || anyhow::anyhow!("inference endpoint 429: insufficient_quota");
        let endpoint = "https://api.openai.com";
        let presets = crate::provider_preset::builtin_presets();
        let mut chain = FallbackChain::new(Some(&backend), "first");
        assert_eq!(
            chain.advance(credit(), false, endpoint, &presets).unwrap(),
            ("second", "out of credit (HTTP 429)".into())
        );
        backend.fallback_policy = Default::default();
        let mut waiting = FallbackChain::new(Some(&backend), "first");
        assert!(!waiting.enabled());
        assert_eq!(
            waiting
                .advance(credit(), false, endpoint, &presets)
                .unwrap_err()
                .to_string(),
            credit().to_string()
        );
        backend.fallback.clear();
        backend.fallback_policy = crate::config::FallbackPolicy::Fallback;
        assert!(!FallbackChain::new(Some(&backend), "first").enabled());
    }

    #[test]
    fn fallback_only_for_exhausted_transients_and_never_across_a_pin() {
        let backend = fallback_backend();
        for status in [408, 429, 502, 503, 504] {
            let mut chain = FallbackChain::new(Some(&backend), "first");
            let error = || anyhow::anyhow!("inference endpoint {status}: unavailable");
            assert_eq!(chain.advance(error(), false, "", &[]).unwrap().0, "second");
            assert_eq!(chain.advance(error(), false, "", &[]).unwrap().0, "third");
            assert_eq!(
                chain
                    .advance(anyhow::anyhow!("request failed: last"), false, "", &[])
                    .unwrap_err()
                    .to_string(),
                error().to_string()
            );
            let mut pinned = FallbackChain::new(Some(&backend), "first");
            assert!(pinned
                .advance(error(), true, "", &[])
                .unwrap_err()
                .to_string()
                .contains("pinned"));
        }
        let mut chain = FallbackChain::new(Some(&backend), "first");
        for status in [400, 401, 403, 404] {
            let error = format!("inference endpoint {status}: request failed");
            assert_eq!(
                chain
                    .advance(anyhow::Error::msg(error.clone()), false, "", &[])
                    .unwrap_err()
                    .to_string(),
                error
            );
        }
    }

    #[test]
    fn fallback_deadline_uses_future_reset_headers() {
        use std::time::{Duration, UNIX_EPOCH};
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for (header, value, seconds) in [
            ("retry-after", "15", 15),
            ("retry-after", "90000", 86400),
            ("retry-after", "18446744073709551615", 86400),
            ("x-ratelimit-reset", "1700900000", 86400),
            ("retry-after", "Tue, 14 Nov 2023 22:13:35 GMT", 15),
            ("x-ratelimit-reset", "1700000030", 30),
            ("x-ratelimit-reset", "1700000030000", 30),
        ] {
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(header, value.parse().unwrap());
            assert_eq!(
                quota_reset(&headers, now),
                Some(now + Duration::from_secs(seconds))
            );
            let backend = fallback_backend();
            let mut chain = FallbackChain::new(Some(&backend), "first");
            let rate_limit = crate::agentic::DispatchError::http_status(
                "inference endpoint 429: rate limit".into(),
            )
            .with_status((429, quota_reset(&headers, now)));
            chain.advance(rate_limit.into(), false, "", &[]).unwrap();
            assert_eq!(chain.reset_at, Some(now + Duration::from_secs(seconds)));
            headers.insert(header, "0".parse().unwrap());
            assert!(quota_reset(&headers, now).is_none());
        }
    }

    #[tokio::test]
    async fn with_backoff_gives_up_after_max_retries() {
        let calls = Cell::new(0u32);
        let result: anyhow::Result<&str> = with_backoff(&RetryPolicy::immediate(3), || {
            calls.set(calls.get() + 1);
            async move { Err(err("vLLM returned 503 Service Unavailable: down")) }
        })
        .await;
        let e = result.unwrap_err();
        assert!(e.to_string().contains("503"), "last error preserved: {e}");
        assert_eq!(calls.get(), 4, "1 initial + 3 retries");
    }

    #[tokio::test]
    async fn with_backoff_notify_fires_callback_before_each_sleep() {
        let calls = Cell::new(0u32);
        let notified = Cell::new(0u32);
        let result: anyhow::Result<&str> = with_backoff_notify(
            &RetryPolicy::immediate(3),
            || {
                let n = calls.get() + 1;
                calls.set(n);
                async move {
                    if n <= 2 {
                        Err(err("vLLM returned 503 Service Unavailable: down"))
                    } else {
                        Ok("ok")
                    }
                }
            },
            |_, _| {
                notified.set(notified.get() + 1);
            },
        )
        .await;
        assert_eq!(result.unwrap(), "ok");
        assert_eq!(calls.get(), 3, "two retries then success");
        assert_eq!(
            notified.get(),
            2,
            "callback fired once before each retry sleep"
        );
    }

    #[tokio::test]
    async fn error_aware_retry_callback_receives_the_failed_attempt() {
        let calls = Cell::new(0u32);
        let saw_error = Cell::new(false);
        let result: anyhow::Result<&str> = with_backoff_notify_error(
            &RetryPolicy::immediate(1),
            || {
                let n = calls.get() + 1;
                calls.set(n);
                async move {
                    if n == 1 {
                        Err(err("vLLM returned 503 Service Unavailable: sentinel"))
                    } else {
                        Ok("ok")
                    }
                }
            },
            |_, _, error| {
                saw_error.set(error.to_string().contains("sentinel"));
            },
        )
        .await;
        assert_eq!(result.unwrap(), "ok");
        assert!(saw_error.get(), "callback receives the typed retry error");
    }

    #[test]
    #[serial_test::serial(anthropic_loop_env)]
    fn for_local_inference_is_more_patient_than_default() {
        let _env = without_retry_overrides();
        let local = RetryPolicy::for_local_inference();
        let default = RetryPolicy::default();
        assert!(
            local.max_retries > default.max_retries,
            "local policy must allow more retries"
        );
        assert!(
            local.max > default.max,
            "local policy must have a longer backoff ceiling"
        );
    }

    #[test]
    fn hosted_inference_defaults_retry_only_once() {
        let hosted = RetryPolicy::hosted_inference_defaults();
        assert_eq!(
            hosted.max_retries, 1,
            "a hosted 120-second deadline must not expand into a seven-attempt retry storm"
        );
        assert_eq!(hosted.base, Duration::from_millis(500));
        assert_eq!(hosted.max, Duration::from_secs(8));
    }

    #[test]
    #[serial_test::serial(anthropic_loop_env)]
    fn from_env_or_starts_from_provided_base() {
        let _env = without_retry_overrides();
        // No env vars set — result must equal the base.
        let base = RetryPolicy {
            max_retries: 9,
            base: Duration::from_secs(3),
            max: Duration::from_secs(60),
            jitter: false,
        };
        let result = RetryPolicy::from_env_or(base.clone());
        assert_eq!(result.max_retries, 9);
        assert_eq!(result.base, Duration::from_secs(3));
        assert_eq!(result.max, Duration::from_secs(60));
        assert!(!result.jitter);
    }
}
