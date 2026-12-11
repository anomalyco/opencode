//! Queued media generation polling, status, and retry helpers mirroring `packages/ai/src/generation.ts`.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use futures_core::Stream;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::client::RunOptions;
use crate::error::{AiError, AiErrorReason, Result, TimeoutScope};
use crate::secret::Secret;

/// Default delay between status polls (5 seconds).
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Default overall polling deadline (10 minutes).
pub const DEFAULT_POLL_TIMEOUT: Duration = Duration::from_secs(600);

#[cfg(feature = "transcription")]
const READ_RETRY_MAX_ATTEMPTS: usize = 8;
#[cfg(feature = "transcription")]
const READ_RETRY_BASE_DELAY: Duration = Duration::from_secs(1);
#[cfg(feature = "transcription")]
const READ_RETRY_MAX_DELAY: Duration = Duration::from_secs(30);

/// A submitted queued generation. Store `id` with the provider and model ID to read the job later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
}

/// Progress observation emitted while polling a queued generation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressEvent {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
}

/// One status read of a submitted generation.
#[derive(Debug)]
pub enum JobStatus {
    Running {
        /// Normalized 0..1 when the provider reports progress.
        progress: Option<f64>,
    },
    Completed,
    Failed {
        error: AiError,
    },
    Cancelled,
    Expired,
}

impl JobStatus {
    pub fn is_terminal(&self) -> bool {
        !matches!(self, Self::Running { .. })
    }

    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    pub fn is_completed(&self) -> bool {
        matches!(self, Self::Completed)
    }

    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    pub fn status_str(&self) -> &'static str {
        match self {
            Self::Running { .. } => "running",
            Self::Completed => "completed",
            Self::Failed { .. } => "failed",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        }
    }
}

/// Result of submitting a queued job (`start`).
#[derive(Debug)]
pub struct StartedJob {
    pub id: String,
    pub status: JobStatus,
}

/// Options for job-by-ID calls (`status`, `result`, `cancel`).
#[derive(Clone, Default)]
pub struct JobOptions {
    pub api_key: Option<Secret>,
    pub run: RunOptions,
}

impl JobOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    pub fn run(mut self, run: RunOptions) -> Self {
        self.run = run;
        self
    }
}

/// How a queued generation is polled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollConfig {
    /// Delay between status reads (defaults to 5s; set `Duration::ZERO` for instant polling in tests).
    pub interval: Duration,
    /// Deadline for the entire wait (defaults to 10 minutes).
    pub timeout: Duration,
}

impl Default for PollConfig {
    fn default() -> Self {
        Self {
            interval: DEFAULT_POLL_INTERVAL,
            timeout: DEFAULT_POLL_TIMEOUT,
        }
    }
}

impl PollConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

/// Polling and per-call runtime options for `generate_with` / `stream_with` on queued modalities.
#[derive(Clone, Default)]
pub struct AwaitOptions {
    pub poll: PollConfig,
    pub run: RunOptions,
}

impl AwaitOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn poll(mut self, poll: PollConfig) -> Self {
        self.poll = poll;
        self
    }

    pub fn run(mut self, run: RunOptions) -> Self {
        self.run = run;
        self
    }
}

/// Explicit state machine for polling a queued generation until terminal status and result fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PollPhase {
    PollStatus,
    SleepUntilNextPoll,
    FetchResult,
}

impl PollPhase {
    fn from_initial(status: &JobStatus) -> Self {
        match status {
            JobStatus::Running { .. } => Self::PollStatus,
            JobStatus::Completed
            | JobStatus::Failed { .. }
            | JobStatus::Cancelled
            | JobStatus::Expired => Self::FetchResult,
        }
    }
}

/// Retry transient failures on idempotent GET reads (`status` and `result`), mirroring TS `READ_RETRY`.
#[cfg(feature = "transcription")]
pub(crate) async fn retry_read<T, F, Fut>(mut op: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut attempt = 0usize;
    let mut backoff = READ_RETRY_BASE_DELAY;
    loop {
        match op().await {
            Ok(val) => return Ok(val),
            Err(err) if err.is_retryable() && attempt < READ_RETRY_MAX_ATTEMPTS => {
                let delay = err
                    .retry_after_ms()
                    .map(Duration::from_millis)
                    .map_or(backoff, |d| backoff.max(d))
                    .min(READ_RETRY_MAX_DELAY);
                tokio::time::sleep(delay).await;
                attempt += 1;
                backoff = (backoff * 2).min(READ_RETRY_MAX_DELAY);
            }
            Err(err) => return Err(err),
        }
    }
}

/// Poll a started generation until it reaches a terminal status, then fetch its result.
///
/// Respects `poll.timeout` across polling and result fetch, failing with [`AiErrorReason::Timeout`]
/// (`scope: TimeoutScope::Poll`, non-retryable).
pub async fn poll_wait<R, StatusF, StatusFut, ResultF, ResultFut>(
    started: StartedJob,
    poll: PollConfig,
    mut read_status: StatusF,
    read_result: ResultF,
) -> Result<R>
where
    StatusF: FnMut() -> StatusFut,
    StatusFut: Future<Output = Result<JobStatus>>,
    ResultF: FnOnce() -> ResultFut,
    ResultFut: Future<Output = Result<R>>,
{
    let id = started.id;
    let timeout = poll.timeout;
    let deadline = Instant::now() + timeout;
    let mut phase = PollPhase::from_initial(&started.status);

    let work = async {
        loop {
            match phase {
                PollPhase::PollStatus => match read_status().await? {
                    JobStatus::Running { .. } => phase = PollPhase::SleepUntilNextPoll,
                    JobStatus::Completed
                    | JobStatus::Failed { .. }
                    | JobStatus::Cancelled
                    | JobStatus::Expired => phase = PollPhase::FetchResult,
                },
                PollPhase::SleepUntilNextPoll => {
                    if !poll.interval.is_zero() {
                        tokio::time::sleep(poll.interval).await;
                    }
                    phase = PollPhase::PollStatus;
                }
                PollPhase::FetchResult => return read_result().await,
            }
        }
    };

    tokio::time::timeout_at(deadline, work)
        .await
        .map_err(|_| poll_timeout_error(&id, timeout))?
}

/// Stream progress observations while polling a started generation, then emit expanded result events.
///
/// Mirrors `resultEvents` in `packages/ai/src/generation.ts`: every poll, every sleep between polls,
/// and the final result fetch are bounded by `deadline`.
pub fn poll_stream<R, E, Expand, StatusF, StatusFut, ResultF, ResultFut>(
    started: StartedJob,
    poll: PollConfig,
    expand: Expand,
    mut read_status: StatusF,
    read_result: ResultF,
) -> Pin<Box<dyn Stream<Item = Result<E>> + Send>>
where
    R: Send + 'static,
    E: Send + 'static,
    Expand: FnOnce(R) -> Vec<E> + Send + 'static,
    StatusF: FnMut() -> StatusFut + Send + 'static,
    StatusFut: Future<Output = Result<JobStatus>> + Send + 'static,
    ResultF: FnOnce() -> ResultFut + Send + 'static,
    ResultFut: Future<Output = Result<R>> + Send + 'static,
    E: From<ProgressEvent>,
{
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<E>>(16);
    tokio::spawn(async move {
        let id = started.id;
        let timeout = poll.timeout;
        let deadline = Instant::now() + timeout;
        let mut phase = PollPhase::from_initial(&started.status);

        loop {
            match phase {
                PollPhase::PollStatus => {
                    match run_within(read_status(), &id, timeout, deadline).await {
                        Ok(JobStatus::Running { progress }) => {
                            if tx
                                .send(Ok(E::from(ProgressEvent {
                                    id: id.clone(),
                                    progress,
                                })))
                                .await
                                .is_err()
                            {
                                return;
                            }
                            phase = PollPhase::SleepUntilNextPoll;
                        }
                        Ok(
                            JobStatus::Completed
                            | JobStatus::Failed { .. }
                            | JobStatus::Cancelled
                            | JobStatus::Expired,
                        ) => phase = PollPhase::FetchResult,
                        Err(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                    }
                }
                PollPhase::SleepUntilNextPoll => {
                    if !poll.interval.is_zero() {
                        let sleep_until = (Instant::now() + poll.interval).min(deadline);
                        tokio::time::sleep_until(sleep_until).await;
                        if Instant::now() >= deadline {
                            let _ = tx.send(Err(poll_timeout_error(&id, timeout))).await;
                            return;
                        }
                    }
                    phase = PollPhase::PollStatus;
                }
                PollPhase::FetchResult => {
                    match run_within(read_result(), &id, timeout, deadline).await {
                        Ok(result) => {
                            for event in expand(result) {
                                if tx.send(Ok(event)).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(Err(err)).await;
                        }
                    }
                    return;
                }
            }
        }
    });

    Box::pin(futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }))
}

async fn run_within<T>(
    fut: impl Future<Output = Result<T>>,
    id: &str,
    timeout: Duration,
    deadline: Instant,
) -> Result<T> {
    if Instant::now() >= deadline {
        return Err(poll_timeout_error(id, timeout));
    }
    tokio::time::timeout_at(deadline, fut)
        .await
        .map_err(|_| poll_timeout_error(id, timeout))?
}

pub(crate) fn poll_timeout_error(id: &str, timeout: Duration) -> AiError {
    let millis_f64 = timeout.as_secs_f64() * 1000.0;
    let timeout_ms = if millis_f64 <= 0.0 {
        0
    } else {
        millis_f64.ceil().min(u64::MAX as f64) as u64
    };
    AiError::new(AiErrorReason::Timeout {
        message: format!("Generation {id} did not finish within {timeout_ms}ms"),
        body: None,
        http: None,
        scope: Some(TimeoutScope::Poll),
        timeout_ms: Some(timeout_ms),
        operation: None,
        url: None,
    })
}
