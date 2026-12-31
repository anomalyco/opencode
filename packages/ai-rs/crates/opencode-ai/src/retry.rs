//! Default-on retry policy, options, and execution helpers.

use std::collections::hash_map::RandomState;
use std::fmt;
use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_core::Stream;
use futures_util::StreamExt;

use crate::error::{AiError, AiErrorReason, NetworkDelivery, Result, retry_hint};
use crate::media::job::Clock;

const DEFAULT_MAX_RETRIES: u32 = 2;
const DEFAULT_MAX_DELAY: Duration = Duration::from_secs(60);
const INITIAL_DELAY_MS: f64 = 2_000.0;
const MAX_BACKOFF_MS: f64 = 10_000.0;
// A timed-out attempt already waited before failing, so cap default timeout retries below large retry budgets.
const MAX_TIMEOUT_RETRIES: u32 = 3;
// Only codes that fail before a connection exists: a dropped interface or route can also fail a response being read.
const NOT_SENT_CODES: &[&str] = &["ECONNREFUSED", "ENOTFOUND", "EAI_AGAIN"];

type ShouldRetryFn = dyn Fn(&AiError, u32) -> bool + Send + Sync;
type OnRetryFn = dyn Fn(&RetryEvent<'_>) + Send + Sync;

/// Details passed to [`RetryOptions::on_retry`] before each retry wait.
#[derive(Debug)]
#[non_exhaustive]
pub struct RetryEvent<'a> {
    /// 1-based retry number (`1` = first retry after the initial failure).
    pub attempt: u32,
    /// Delay before the retry attempt starts.
    pub delay: Duration,
    /// Error that triggered this retry.
    pub error: &'a AiError,
}

impl<'a> RetryEvent<'a> {
    /// Create a new `RetryEvent`.
    pub fn new(attempt: u32, delay: Duration, error: &'a AiError) -> Self {
        Self {
            attempt,
            delay,
            error,
        }
    }
}

/// Retry configuration for [`crate::ClientBuilder::retry`] and [`RetryPolicy`].
///
/// Defaults to `max_retries = 2` and `max_delay = 60s`.
#[derive(Clone)]
pub struct RetryOptions {
    max_retries: u32,
    max_delay: Duration,
    should_retry: Option<Arc<ShouldRetryFn>>,
    on_retry: Option<Arc<OnRetryFn>>,
}

impl Default for RetryOptions {
    fn default() -> Self {
        Self {
            max_retries: DEFAULT_MAX_RETRIES,
            max_delay: DEFAULT_MAX_DELAY,
            should_retry: None,
            on_retry: None,
        }
    }
}

impl fmt::Debug for RetryOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetryOptions")
            .field("max_retries", &self.max_retries)
            .field("max_delay", &self.max_delay)
            .field("should_retry", &self.should_retry.as_ref().map(|_| "<fn>"))
            .field("on_retry", &self.on_retry.as_ref().map(|_| "<fn>"))
            .finish()
    }
}

impl RetryOptions {
    /// Create retry options with the defaults (`max_retries = 2`, `max_delay = 60s`).
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the maximum number of retries after the initial attempt (`0` disables retries).
    pub fn max_retries(mut self, max_retries: u32) -> Self {
        self.max_retries = max_retries;
        self
    }

    /// Set the hard cap on any single wait, including server `retry-after`.
    pub fn max_delay(mut self, max_delay: Duration) -> Self {
        self.max_delay = max_delay;
        self
    }

    /// Override which errors retry. Receives the error and the 1-based retry number.
    pub fn should_retry<F>(mut self, predicate: F) -> Self
    where
        F: Fn(&AiError, u32) -> bool + Send + Sync + 'static,
    {
        self.should_retry = Some(Arc::new(predicate));
        self
    }

    /// Register an observer invoked before each retry wait.
    pub fn on_retry<F>(mut self, observer: F) -> Self
    where
        F: Fn(&RetryEvent<'_>) + Send + Sync + 'static,
    {
        self.on_retry = Some(Arc::new(observer));
        self
    }

    /// Disabled retry options (`max_retries = 0`).
    pub(crate) fn disabled() -> Self {
        Self {
            max_retries: 0,
            ..Self::default()
        }
    }

    /// Whether retries are disabled.
    pub(crate) fn is_disabled(&self) -> bool {
        self.max_retries == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetryKind {
    Standard,
    #[allow(dead_code)]
    Unexecuted,
}

/// Stateful exponential-backoff retry policy (2s → 10s with 0.8x–1.2x jitter).
///
/// Honors `retry_after` on `RateLimit` and `Provider` errors, clamps each wait to `max_delay`,
/// stops after `max_retries`, and caps `Timeout` retries at 3 unless `should_retry` is set.
#[derive(Debug)]
pub struct RetryPolicy {
    options: RetryOptions,
    kind: RetryKind,
    attempt: u32,
    timeouts: u32,
}

impl RetryPolicy {
    /// Create a policy using `options` and the default `AiError::is_retryable` predicate.
    pub fn new(options: RetryOptions) -> Self {
        Self::with_kind(options, RetryKind::Standard)
    }

    pub(crate) fn with_kind(options: RetryOptions, kind: RetryKind) -> Self {
        Self {
            options,
            kind,
            attempt: 0,
            timeouts: 0,
        }
    }

    /// Return the delay before the next retry, or `None` when `error` should not be retried.
    ///
    /// Invokes [`RetryOptions::on_retry`] when returning `Some`.
    pub fn next_delay(&mut self, error: &AiError) -> Option<Duration> {
        let next_attempt = self.attempt.checked_add(1)?;
        if next_attempt > self.options.max_retries {
            return None;
        }
        let is_timeout = matches!(error.reason(), AiErrorReason::Timeout { .. });
        let allowed = match &self.options.should_retry {
            Some(predicate) => predicate(error, next_attempt),
            None => {
                let base = match self.kind {
                    RetryKind::Standard => error.is_retryable(),
                    RetryKind::Unexecuted => is_unexecuted(error),
                };
                base && (!is_timeout || self.timeouts < MAX_TIMEOUT_RETRIES)
            }
        };
        if !allowed {
            return None;
        }

        let delay = compute_delay(self.attempt, error, self.options.max_delay, unit_random());
        self.attempt = next_attempt;
        if is_timeout {
            self.timeouts += 1;
        }
        if let Some(observer) = &self.options.on_retry {
            observer(&RetryEvent {
                attempt: next_attempt,
                delay,
                error,
            });
        }
        Some(delay)
    }
}

/// Whether a billed one-shot call clearly never ran on the provider.
pub(crate) fn is_unexecuted(error: &AiError) -> bool {
    if matches!(error.reason(), AiErrorReason::ContentFilter) {
        return false;
    }
    if let Some(hint) = retry_hint(error.http()) {
        return hint;
    }
    match error.reason() {
        AiErrorReason::RateLimit { .. } => true,
        AiErrorReason::Provider { .. } => matches!(error.status(), Some(503 | 529)),
        AiErrorReason::Network { delivery, .. } => {
            error.is_retryable()
                && (*delivery == Some(NetworkDelivery::NotSent)
                    || error.code().is_some_and(|c| NOT_SENT_CODES.contains(&c)))
        }
        _ => false,
    }
}

fn compute_delay(
    prev_attempts: u32,
    error: &AiError,
    max_delay: Duration,
    random: f64,
) -> Duration {
    let factor = 2f64.powi(prev_attempts.min(3) as i32);
    let base_ms = (INITIAL_DELAY_MS * factor).min(MAX_BACKOFF_MS);
    let jittered_ms = base_ms * (0.8 + 0.4 * random.clamp(0.0, 1.0));
    let retry_after = match error.reason() {
        AiErrorReason::RateLimit { retry_after, .. }
        | AiErrorReason::Provider { retry_after, .. } => *retry_after,
        _ => None,
    };
    let backoff = Duration::from_millis(jittered_ms.ceil() as u64);
    let waited = match retry_after {
        Some(server) => backoff.max(server),
        None => backoff,
    };
    waited.min(max_delay)
}

fn unit_random() -> f64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    let bits = hasher.finish() >> 11;
    (bits as f64) * (1.0 / ((1u64 << 53) as f64))
}

pub(crate) async fn retry_future<T, F, Fut>(
    options: &RetryOptions,
    kind: RetryKind,
    clock: &dyn Clock,
    mut op: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    if options.is_disabled() {
        return op().await;
    }
    let mut policy = RetryPolicy::with_kind(options.clone(), kind);
    loop {
        match op().await {
            Ok(value) => return Ok(value),
            Err(err) => match policy.next_delay(&err) {
                Some(delay) => clock.sleep(delay).await,
                None => return Err(err),
            },
        }
    }
}

enum RetryStreamPhase<S> {
    AwaitingFirst(S),
    Emitting(S),
    Done,
}

struct RetryStreamState<S, F> {
    phase: RetryStreamPhase<S>,
    policy: RetryPolicy,
    clock: Arc<dyn Clock>,
    open: F,
}

/// Open a stream with retries, and continue retrying failures that occur before the first `Ok`
/// event is yielded. Once any event is emitted, subsequent failures propagate without retrying.
pub(crate) async fn retry_stream<T, S, F, Fut>(
    options: &RetryOptions,
    kind: RetryKind,
    clock: Arc<dyn Clock>,
    mut open: F,
) -> Result<Pin<Box<dyn Stream<Item = Result<T>> + Send>>>
where
    T: Send + 'static,
    S: Stream<Item = Result<T>> + Send + Unpin + 'static,
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = Result<S>> + Send + 'static,
{
    if options.is_disabled() {
        return Ok(Box::pin(open().await?));
    }
    let mut policy = RetryPolicy::with_kind(options.clone(), kind);
    let initial = loop {
        match open().await {
            Ok(stream) => break stream,
            Err(err) => match policy.next_delay(&err) {
                Some(delay) => clock.sleep(delay).await,
                None => return Err(err),
            },
        }
    };
    let state = RetryStreamState {
        phase: RetryStreamPhase::AwaitingFirst(initial),
        policy,
        clock,
        open,
    };
    let stream = futures_util::stream::unfold(state, |mut st| async move {
        loop {
            match std::mem::replace(&mut st.phase, RetryStreamPhase::Done) {
                RetryStreamPhase::Done => return None,
                RetryStreamPhase::Emitting(mut inner) => match inner.next().await {
                    Some(item) => {
                        st.phase = RetryStreamPhase::Emitting(inner);
                        return Some((item, st));
                    }
                    None => return None,
                },
                RetryStreamPhase::AwaitingFirst(mut inner) => match inner.next().await {
                    Some(Ok(event)) => {
                        st.phase = RetryStreamPhase::Emitting(inner);
                        return Some((Ok(event), st));
                    }
                    None => return None,
                    Some(Err(err)) => {
                        let mut current_err = err;
                        loop {
                            let Some(delay) = st.policy.next_delay(&current_err) else {
                                return Some((Err(current_err), st));
                            };
                            st.clock.sleep(delay).await;
                            match (st.open)().await {
                                Ok(next) => {
                                    st.phase = RetryStreamPhase::AwaitingFirst(next);
                                    break;
                                }
                                Err(open_err) => current_err = open_err,
                            }
                        }
                    }
                },
            }
        }
    });
    Ok(Box::pin(stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use futures_util::future::BoxFuture;

    use crate::error::{HttpContext, ProviderProblem, TransportOperation, TransportType};

    #[derive(Default)]
    struct RecordingClock {
        sleeps: Mutex<Vec<Duration>>,
    }

    impl Clock for RecordingClock {
        fn now_ms(&self) -> u64 {
            0
        }

        fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
            self.sleeps.lock().unwrap().push(duration);
            Box::pin(async {})
        }
    }

    fn http_ctx(status: u16, headers: &[(&str, &str)]) -> HttpContext {
        let mut map = BTreeMap::new();
        for (k, v) in headers {
            map.insert((*k).to_owned(), (*v).to_owned());
        }
        HttpContext {
            url: "https://example.test/v1".into(),
            status,
            headers: map,
        }
    }

    fn rate_limit(retry_after: Option<Duration>) -> AiError {
        AiError::new(
            AiErrorReason::RateLimit {
                retry_after,
                rate_limit: None,
            },
            "slow down",
        )
    }

    fn provider_err(
        status: u16,
        headers: &[(&str, &str)],
        retry_after: Option<Duration>,
    ) -> AiError {
        AiError::new(
            AiErrorReason::Provider {
                problem: ProviderProblem::Internal,
                retry_after,
            },
            format!("http {status}"),
        )
        .with_http(Some(http_ctx(status, headers)))
    }

    fn timeout_err() -> AiError {
        AiError::new(
            AiErrorReason::Timeout {
                operation: Some(TransportOperation::Request),
                scope: None,
                timeout: None,
                url: None,
            },
            "timed out",
        )
    }

    fn network_err(
        code: Option<&str>,
        message: &str,
        delivery: Option<NetworkDelivery>,
    ) -> AiError {
        AiError::new(
            AiErrorReason::Network {
                transport: TransportType::Http,
                operation: TransportOperation::Request,
                url: None,
                phase: None,
                delivery,
                recovery: None,
            },
            message,
        )
        .with_code(code.map(str::to_owned))
    }

    #[test]
    fn tls_certificate_failures_are_not_retryable() {
        assert!(
            !network_err(Some("DEPTH_ZERO_SELF_SIGNED_CERT"), "self signed", None).is_retryable()
        );
        assert!(
            !network_err(Some("ERR_TLS_CERT_ALTNAME_INVALID"), "mismatch", None).is_retryable()
        );
        assert!(!network_err(None, "certificate verify failed", None).is_retryable());
        assert!(!network_err(None, "self-signed certificate in chain", None).is_retryable());
        assert!(network_err(Some("ECONNRESET"), "reset", None).is_retryable());
    }

    #[test]
    fn policy_defaults_backoff_and_observer() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_cb = seen.clone();
        let opts = RetryOptions::default().on_retry(move |ev| {
            seen_cb.lock().unwrap().push((ev.attempt, ev.delay));
        });
        assert!(format!("{opts:?}").contains("<fn>"));
        let mut policy = RetryPolicy::new(opts);
        let d1 = policy.next_delay(&rate_limit(None)).unwrap();
        let d2 = policy.next_delay(&rate_limit(None)).unwrap();
        assert!(policy.next_delay(&rate_limit(None)).is_none());
        assert!((1_600..=2_400).contains(&d1.as_millis()));
        assert!((3_200..=4_800).contains(&d2.as_millis()));
        assert_eq!(*seen.lock().unwrap(), vec![(1, d1), (2, d2)]);
    }

    #[test]
    fn policy_honors_retry_after_and_clamps_to_max_delay() {
        let mut policy = RetryPolicy::new(RetryOptions::new().max_retries(3));
        assert_eq!(
            policy.next_delay(&rate_limit(Some(Duration::from_secs(15)))),
            Some(Duration::from_secs(15))
        );
        assert_eq!(
            policy.next_delay(&provider_err(503, &[], Some(Duration::from_secs(120)))),
            Some(Duration::from_secs(60))
        );
        let mut capped = RetryPolicy::new(RetryOptions::new().max_delay(Duration::from_secs(5)));
        assert_eq!(
            capped.next_delay(&rate_limit(Some(Duration::from_secs(20)))),
            Some(Duration::from_secs(5))
        );
    }

    #[test]
    fn policy_caps_timeout_retries_unless_overridden() {
        let mut default_policy = RetryPolicy::new(RetryOptions::new().max_retries(10));
        let count = (0..6)
            .filter(|_| default_policy.next_delay(&timeout_err()).is_some())
            .count();
        assert_eq!(count, 3);

        let mut custom =
            RetryPolicy::new(RetryOptions::new().max_retries(5).should_retry(|_, _| true));
        let count = (0..6)
            .filter(|_| custom.next_delay(&timeout_err()).is_some())
            .count();
        assert_eq!(count, 5);
    }

    #[test]
    fn unexecuted_predicate_matches_only_unrun_failures() {
        assert!(is_unexecuted(&rate_limit(None)));
        assert!(is_unexecuted(&provider_err(503, &[], None)));
        assert!(is_unexecuted(&provider_err(529, &[], None)));
        assert!(!is_unexecuted(&provider_err(500, &[], None)));
        assert!(is_unexecuted(&provider_err(
            500,
            &[("x-should-retry", "true")],
            None
        )));
        assert!(!is_unexecuted(&provider_err(
            503,
            &[("x-should-retry", "false")],
            None
        )));
        assert!(!is_unexecuted(&AiError::new(
            AiErrorReason::ContentFilter,
            "blocked"
        )));
        assert!(is_unexecuted(&network_err(
            Some("ECONNREFUSED"),
            "refused",
            None
        )));
        assert!(is_unexecuted(&network_err(Some("ENOTFOUND"), "dns", None)));
        assert!(is_unexecuted(&network_err(Some("EAI_AGAIN"), "dns", None)));
        assert!(!is_unexecuted(&network_err(
            Some("ECONNRESET"),
            "reset",
            None
        )));
        assert!(is_unexecuted(&network_err(
            None,
            "unsent",
            Some(NetworkDelivery::NotSent)
        )));
        assert!(!is_unexecuted(&network_err(
            Some("CERT_HAS_EXPIRED"),
            "expired",
            Some(NetworkDelivery::NotSent),
        )));
        assert!(!is_unexecuted(&timeout_err()));
    }

    #[tokio::test]
    async fn retry_stream_retries_before_first_event_only() {
        let clock = Arc::new(RecordingClock::default());
        let opens = Arc::new(AtomicUsize::new(0));
        let opens_cb = opens.clone();
        let stream = retry_stream(
            &RetryOptions::default(),
            RetryKind::Standard,
            clock.clone(),
            move || {
                let n = opens_cb.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    match n {
                        1 => Err(rate_limit(None)),
                        2 => Ok(futures_util::stream::iter(vec![Err(rate_limit(None))])),
                        _ => Ok(futures_util::stream::iter(vec![Ok("ok")])),
                    }
                }
            },
        )
        .await
        .unwrap();
        let items: Vec<_> = stream.collect().await;
        assert_eq!(opens.load(Ordering::SeqCst), 3);
        assert_eq!(clock.sleeps.lock().unwrap().len(), 2);
        assert_eq!(items.len(), 1);
        assert_eq!(*items[0].as_ref().unwrap(), "ok");

        // After emitting one Ok item, a subsequent error must not trigger a retry.
        let opens2 = Arc::new(AtomicUsize::new(0));
        let opens2_cb = opens2.clone();
        let stream2 = retry_stream(
            &RetryOptions::default(),
            RetryKind::Standard,
            Arc::new(RecordingClock::default()),
            move || {
                opens2_cb.fetch_add(1, Ordering::SeqCst);
                async move {
                    Ok(futures_util::stream::iter(vec![
                        Ok("first"),
                        Err(rate_limit(None)),
                    ]))
                }
            },
        )
        .await
        .unwrap();
        let items2: Vec<_> = stream2.collect().await;
        assert_eq!(opens2.load(Ordering::SeqCst), 1);
        assert_eq!(items2.len(), 2);
        assert!(items2[0].is_ok());
        assert!(items2[1].is_err());
    }

    #[tokio::test]
    async fn retry_future_returns_last_error_and_respects_disabled() {
        let clock = RecordingClock::default();
        let calls = AtomicUsize::new(0);
        let err = retry_future(
            &RetryOptions::default(),
            RetryKind::Standard,
            &clock,
            || {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    Err::<(), _>(AiError::new(
                        AiErrorReason::RateLimit {
                            retry_after: None,
                            rate_limit: None,
                        },
                        format!("fail {n}"),
                    ))
                }
            },
        )
        .await
        .unwrap_err();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(err.message(), "fail 3");

        let calls2 = AtomicUsize::new(0);
        let _ = retry_future(
            &RetryOptions::disabled(),
            RetryKind::Standard,
            &clock,
            || {
                calls2.fetch_add(1, Ordering::SeqCst);
                async { Err::<(), _>(rate_limit(None)) }
            },
        )
        .await;
        assert_eq!(calls2.load(Ordering::SeqCst), 1);
    }

    #[cfg(feature = "reqwest-transport")]
    #[tokio::test]
    async fn per_call_retry_overrides_client_default() {
        use std::sync::atomic::AtomicUsize;

        use crate::api::Api;
        use crate::client::Client;
        use crate::provider::Provider;
        use crate::schema::request::TextRequest;

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_cb = calls.clone();
        let api = Api::custom_language("flaky", move |_| {
            let n = calls_cb.fetch_add(1, Ordering::SeqCst) + 1;
            Err(AiError::new(
                AiErrorReason::RateLimit {
                    retry_after: None,
                    rate_limit: None,
                },
                format!("fail {n}"),
            ))
        });
        let model = Provider::builder("flaky")
            .api(api)
            .build()
            .unwrap()
            .try_model("m")
            .unwrap();

        let retrying = Client::builder()
            .clock(Arc::new(RecordingClock::default()))
            .build()
            .unwrap();
        let err = retrying
            .generate(TextRequest::prompt(model.clone(), "hi"))
            .no_retry()
            .await
            .unwrap_err();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(err.message(), "fail 1");

        calls.store(0, Ordering::SeqCst);
        let disabled = Client::builder()
            .clock(Arc::new(RecordingClock::default()))
            .no_retry()
            .build()
            .unwrap();
        let err = disabled
            .generate(TextRequest::prompt(model, "hi"))
            .retry(RetryOptions::new().max_retries(1))
            .await
            .unwrap_err();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(err.message(), "fail 2");
    }
}
