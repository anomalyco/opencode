//! Queued media generation polling, injectable clock, status, and retry helpers mirroring `packages/ai/src/generation.ts`.

#[cfg(any_queued_media)]
use std::collections::VecDeque;
#[cfg(any_queued_media)]
use std::future::Future;
#[cfg(any_queued_media)]
use std::pin::Pin;
#[cfg(any_queued_media)]
use std::sync::Arc;
#[cfg(any_queued_media)]
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(any_queued_media)]
use futures_core::Stream;
use serde::{Deserialize, Serialize};

use crate::client::RunOptions;
use crate::error::AiError;
#[cfg(any_queued_media)]
use crate::error::{AiErrorReason, Result, TimeoutScope};
use crate::secret::Secret;
use crate::transport::BoxFuture;

/// Default delay between status polls (5 seconds).
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Default overall polling deadline (10 minutes).
pub const DEFAULT_POLL_TIMEOUT: Duration = Duration::from_secs(600);

/// Best-effort deadline for upstream cancel requests triggered when a poll is dropped (5 seconds).
#[cfg(any_queued_media)]
pub(crate) const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(any_queued_media)]
pub(crate) type BoxCancelFn = Box<dyn FnOnce() -> BoxFuture<'static, Result<()>> + Send>;

/// Best-effort upstream cancellation guard armed while a queued job is still running.
///
/// Disarmed once a terminal status or non-drop poll error is observed. If the polling future or
/// stream is dropped before then, spawns a detached cancel bounded by [`CANCEL_TIMEOUT`] on the
/// injected [`Clock`], ignoring errors so dropping never blocks or panics.
#[cfg(any_queued_media)]
struct CancelOnDrop {
    cancel: Option<BoxCancelFn>,
    clock: Arc<dyn Clock>,
    armed: bool,
}

#[cfg(any_queued_media)]
impl CancelOnDrop {
    fn new(cancel: Option<BoxCancelFn>, clock: Arc<dyn Clock>, already_terminal: bool) -> Self {
        Self {
            cancel,
            clock,
            armed: !already_terminal,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

#[cfg(any_queued_media)]
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Some(cancel) = self.cancel.take() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let clock = self.clock.clone();
        handle.spawn(async move {
            let fut = cancel();
            match clock.deadline_sleep(CANCEL_TIMEOUT) {
                Some(sleep) => {
                    tokio::select! {
                        biased;
                        _ = fut => {}
                        () = sleep => {}
                    }
                }
                None => {
                    let _ = fut.await;
                }
            }
        });
    }
}

/// Cap on read-retry backoff for queued `status` and `result` GET calls (30 seconds).
#[cfg(any(feature = "image", feature = "video", feature = "transcription"))]
pub(crate) const READ_RETRY_MAX_DELAY: Duration = Duration::from_secs(30);
/// Maximum retries for transient `status`/`result` GET failures.
#[cfg(any(feature = "image", feature = "video", feature = "transcription"))]
pub(crate) const READ_RETRY_MAX_ATTEMPTS: usize = 8;

/// Injectable time source for polling, read-retry backoff, and expiring-URL timestamps.
///
/// Production uses [`SystemClock`]; tests inject a deterministic fake or instant clock so
/// polling and retry tests never wait on real time.
pub trait Clock: Send + Sync {
    /// Current wall-clock time in epoch milliseconds.
    fn now_ms(&self) -> u64;

    /// Monotonic elapsed milliseconds for deadline tracking; defaults to `now_ms`.
    fn monotonic_ms(&self) -> u64 {
        self.now_ms()
    }

    /// Sleep for `duration` according to this clock.
    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()>;

    /// Future that fires when a deadline of `duration` elapses, or `None` when the clock does
    /// not enforce deadlines (such as zero-delay cassette replay clocks).
    fn deadline_sleep(&self, duration: Duration) -> Option<BoxFuture<'static, ()>> {
        Some(self.sleep(duration))
    }
}

/// Real wall-clock and Tokio timer implementation of [`Clock`].
#[derive(Debug, Default, Clone, Copy)]
#[allow(clippy::exhaustive_structs, reason = "deliberately closed unit struct")]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
            .unwrap_or(0)
    }

    fn monotonic_ms(&self) -> u64 {
        static ORIGIN: std::sync::LazyLock<tokio::time::Instant> =
            std::sync::LazyLock::new(tokio::time::Instant::now);
        ORIGIN.elapsed().as_millis().min(u64::MAX as u128) as u64
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        Box::pin(tokio::time::sleep(duration))
    }
}

/// A submitted queued generation. Store `id` with the provider and model ID to read the job later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Job {
    /// Unique identifier.
    pub id: String,
}

impl Job {
    /// Create a new `Job` from its provider-assigned identifier.
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }
}

/// Progress telemetry reported while a queued generation is running.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct JobProgress {
    /// Normalized `0.0..=1.0` when the provider reports progress.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    /// Provider-defined render window, when a result is produced in segments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<u64>,
    /// Total number of render windows, when reported.
    #[serde(rename = "totalWindows", skip_serializing_if = "Option::is_none")]
    pub total_windows: Option<u64>,
    /// Seconds of output rendered so far, when reported.
    #[serde(rename = "renderedSeconds", skip_serializing_if = "Option::is_none")]
    pub rendered_seconds: Option<f64>,
    /// Estimated seconds remaining until completion, when reported.
    #[serde(rename = "etaSeconds", skip_serializing_if = "Option::is_none")]
    pub eta_seconds: Option<f64>,
    /// Provider-defined queue position while queued.
    #[serde(rename = "queuePosition", skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<u64>,
    /// Estimated queue wait time in seconds while queued.
    #[serde(rename = "queueWaitSeconds", skip_serializing_if = "Option::is_none")]
    pub queue_wait_seconds: Option<f64>,
    /// Provider-defined render phase (e.g. `"refining"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// Current render step, when reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<u64>,
    /// Total render steps, when reported.
    #[serde(rename = "totalSteps", skip_serializing_if = "Option::is_none")]
    pub total_steps: Option<u64>,
    /// Current refinement step, when reported.
    #[serde(rename = "refineStep", skip_serializing_if = "Option::is_none")]
    pub refine_step: Option<u64>,
    /// Total refinement steps, when reported.
    #[serde(rename = "refineTotal", skip_serializing_if = "Option::is_none")]
    pub refine_total: Option<u64>,
    /// Progressive previews safe to play while the final result is still rendering.
    #[serde(rename = "previewUrls", skip_serializing_if = "Option::is_none")]
    pub preview_urls: Option<Vec<String>>,
}

/// Progress observation emitted while polling a queued generation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ProgressEvent {
    /// Unique identifier.
    pub id: String,
    /// Optional completion progress in `0.0..=1.0`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    /// Provider-defined render window, when a result is produced in segments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<u64>,
    /// Total number of render windows, when reported.
    #[serde(rename = "totalWindows", skip_serializing_if = "Option::is_none")]
    pub total_windows: Option<u64>,
    /// Seconds of output rendered so far, when reported.
    #[serde(rename = "renderedSeconds", skip_serializing_if = "Option::is_none")]
    pub rendered_seconds: Option<f64>,
    /// Estimated seconds remaining until completion, when reported.
    #[serde(rename = "etaSeconds", skip_serializing_if = "Option::is_none")]
    pub eta_seconds: Option<f64>,
    /// Provider-defined render phase (e.g. `"refining"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// Current refinement step, when reported.
    #[serde(rename = "refineStep", skip_serializing_if = "Option::is_none")]
    pub refine_step: Option<u64>,
    /// Total refinement steps, when reported.
    #[serde(rename = "refineTotal", skip_serializing_if = "Option::is_none")]
    pub refine_total: Option<u64>,
    /// Progressive previews safe to play while the final result is still rendering.
    #[serde(rename = "previewUrls", skip_serializing_if = "Option::is_none")]
    pub preview_urls: Option<Vec<String>>,
}

/// One status read of a submitted generation.
#[derive(Debug)]
#[non_exhaustive]
pub enum JobStatus {
    /// Running variant.
    Running(Box<JobProgress>),
    /// Completed variant.
    Completed,
    /// Failed variant.
    Failed {
        /// Error details, when present.
        error: AiError,
    },
    /// Cancelled variant.
    Cancelled,
    /// Expired variant.
    Expired,
}

impl From<JobProgress> for JobStatus {
    fn from(progress: JobProgress) -> Self {
        Self::Running(Box::new(progress))
    }
}

impl JobStatus {
    /// Create a running status with no progress telemetry.
    pub fn running() -> Self {
        Self::Running(Box::default())
    }

    /// Return whether terminal.
    pub fn is_terminal(&self) -> bool {
        !matches!(self, Self::Running(_))
    }

    /// Return whether running.
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running(_))
    }

    /// Return whether completed.
    pub fn is_completed(&self) -> bool {
        matches!(self, Self::Completed)
    }

    /// Return whether failed.
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    /// Return the running progress telemetry if this status is [`JobStatus::Running`].
    pub fn as_running(&self) -> Option<&JobProgress> {
        match self {
            Self::Running(progress) => Some(progress),
            _ => None,
        }
    }

    /// Return progress.
    pub fn progress(&self) -> Option<f64> {
        self.as_running().and_then(|p| p.progress)
    }

    /// Return label.
    pub fn label(&self) -> &'static str {
        self.status_str()
    }

    /// Return status str.
    pub fn status_str(&self) -> &'static str {
        match self {
            Self::Running(_) => "running",
            Self::Completed => "completed",
            Self::Failed { .. } => "failed",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        }
    }
}

/// Result of submitting a queued job (`start`).
#[derive(Debug)]
#[cfg(any_queued_media)]
pub(crate) struct StartedJob {
    pub id: String,
    pub status: JobStatus,
}

/// Options for job-by-ID calls (`status`, `result`, `cancel`).
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct JobOptions {
    /// Per-request credential override taking precedence over provider auth.
    pub api_key: Option<Secret>,
    /// Run.
    pub run: RunOptions,
}

impl JobOptions {
    /// Create a new `JobOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set API key.
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Set run.
    pub fn run(mut self, run: RunOptions) -> Self {
        self.run = run;
        self
    }
}

/// How a queued generation is polled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct PollOptions {
    /// Delay between status reads (defaults to 5s; set `Duration::ZERO` for instant polling in tests).
    pub interval: Duration,
    /// Deadline for the entire wait (defaults to 10 minutes).
    pub timeout: Duration,
}

impl Default for PollOptions {
    fn default() -> Self {
        Self {
            interval: DEFAULT_POLL_INTERVAL,
            timeout: DEFAULT_POLL_TIMEOUT,
        }
    }
}

impl PollOptions {
    /// Create a new `PollOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set interval.
    pub fn interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// Set timeout.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

/// Polling and per-call runtime options for `generate` / `stream` call builders on queued modalities.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct AwaitOptions {
    /// Poll.
    pub poll: PollOptions,
    /// Run.
    pub run: RunOptions,
}

impl AwaitOptions {
    /// Create a new `AwaitOptions`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set poll.
    pub fn poll(mut self, poll: PollOptions) -> Self {
        self.poll = poll;
        self
    }

    /// Set run.
    pub fn run(mut self, run: RunOptions) -> Self {
        self.run = run;
        self
    }

    /// Return resolved poll.
    pub fn resolved_poll(&self) -> PollOptions {
        self.poll
    }
}

/// Explicit state machine for polling a queued generation until terminal status and result fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any_queued_media)]
enum PollPhase {
    PollStatus,
    SleepUntilNextPoll,
    FetchResult,
}

#[cfg(any_queued_media)]
impl PollPhase {
    fn from_initial(status: &JobStatus) -> Self {
        match status {
            JobStatus::Running(_) => Self::PollStatus,
            JobStatus::Completed
            | JobStatus::Failed { .. }
            | JobStatus::Cancelled
            | JobStatus::Expired => Self::FetchResult,
        }
    }
}

/// Retry transient failures on idempotent GET reads (`status` and `result`), mirroring TS `READ_RETRY`.
///
/// Up to 8 retries starting at 1s and doubling up to 30s, honoring `retry_after` on
/// `RateLimit`/`Provider` errors (still capped at 30s), sleeping through the injected `clock`.
#[cfg(any(feature = "image", feature = "video", feature = "transcription"))]
pub(crate) async fn retry_read<T, F, Fut>(clock: &Arc<dyn Clock>, mut op: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut attempt = 0usize;
    loop {
        match op().await {
            Ok(val) => return Ok(val),
            Err(err) if err.is_retryable() && attempt < READ_RETRY_MAX_ATTEMPTS => {
                let exp_secs = 1u64.checked_shl(attempt as u32).unwrap_or(30).min(30);
                let base_delay = Duration::from_secs(exp_secs).min(READ_RETRY_MAX_DELAY);
                let delay = match err.reason() {
                    AiErrorReason::RateLimit {
                        retry_after: Some(d),
                        ..
                    }
                    | AiErrorReason::Provider {
                        retry_after: Some(d),
                        ..
                    } => base_delay.max(*d).min(READ_RETRY_MAX_DELAY),
                    _ => base_delay,
                };
                attempt += 1;
                clock.sleep(delay).await;
            }
            Err(err) => return Err(err),
        }
    }
}

/// Poll a started generation until it reaches a terminal status, then fetch its result,
/// using the real system clock.
#[cfg(all(test, feature = "transcription"))]
pub(crate) async fn poll_wait<R, StatusF, StatusFut, ResultF, ResultFut>(
    started: StartedJob,
    poll: PollOptions,
    read_status: StatusF,
    read_result: ResultF,
) -> Result<R>
where
    StatusF: FnMut() -> StatusFut,
    StatusFut: Future<Output = Result<JobStatus>>,
    ResultF: FnOnce() -> ResultFut,
    ResultFut: Future<Output = Result<R>>,
{
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    poll_wait_with_clock(started, poll, &clock, read_status, read_result, None).await
}

/// Poll a started generation until it reaches a terminal status, then fetch its result,
/// bounded by an injectable [`Clock`].
#[cfg(any_queued_media)]
pub(crate) async fn poll_wait_with_clock<R, StatusF, StatusFut, ResultF, ResultFut>(
    started: StartedJob,
    poll: PollOptions,
    clock: &Arc<dyn Clock>,
    mut read_status: StatusF,
    read_result: ResultF,
    cancel: Option<BoxCancelFn>,
) -> Result<R>
where
    StatusF: FnMut() -> StatusFut,
    StatusFut: Future<Output = Result<JobStatus>>,
    ResultF: FnOnce() -> ResultFut,
    ResultFut: Future<Output = Result<R>>,
{
    let started_at = clock.monotonic_ms();
    let mut phase = PollPhase::from_initial(&started.status);
    let mut cancel_guard = CancelOnDrop::new(cancel, clock.clone(), started.status.is_terminal());

    loop {
        match phase {
            PollPhase::PollStatus => {
                let status = match run_within_deadline(
                    read_status(),
                    &started.id,
                    poll.timeout,
                    started_at,
                    clock,
                )
                .await
                {
                    Ok(status) => status,
                    Err(err) => {
                        cancel_guard.disarm();
                        return Err(err);
                    }
                };
                phase = match status {
                    JobStatus::Running(_) => PollPhase::SleepUntilNextPoll,
                    JobStatus::Completed
                    | JobStatus::Failed { .. }
                    | JobStatus::Cancelled
                    | JobStatus::Expired => {
                        cancel_guard.disarm();
                        PollPhase::FetchResult
                    }
                };
            }
            PollPhase::SleepUntilNextPoll => {
                if let Err(err) = sleep_within_deadline(
                    poll.interval,
                    &started.id,
                    poll.timeout,
                    started_at,
                    clock,
                )
                .await
                {
                    cancel_guard.disarm();
                    return Err(err);
                }
                phase = PollPhase::PollStatus;
            }
            PollPhase::FetchResult => {
                cancel_guard.disarm();
                return run_within_deadline(
                    read_result(),
                    &started.id,
                    poll.timeout,
                    started_at,
                    clock,
                )
                .await;
            }
        }
    }
}

/// Stream progress observations while polling a started generation, then emit expanded result events,
/// using the real system clock.
#[cfg(all(test, feature = "transcription"))]
pub(crate) fn poll_stream<R, E, Expand, StatusF, StatusFut, ResultF, ResultFut>(
    started: StartedJob,
    poll: PollOptions,
    expand: Expand,
    mut read_status: StatusF,
    read_result: ResultF,
) -> Pin<Box<dyn Stream<Item = Result<E>> + Send>>
where
    R: Send + 'static,
    E: From<ProgressEvent> + Send + 'static,
    Expand: FnOnce(R) -> Vec<E> + Send + 'static,
    StatusF: FnMut() -> StatusFut + Send + 'static,
    StatusFut: Future<Output = Result<JobStatus>> + Send + 'static,
    ResultF: FnOnce() -> ResultFut + Send + 'static,
    ResultFut: Future<Output = Result<R>> + Send + 'static,
{
    poll_stream_with_clock(
        started,
        poll,
        Arc::new(SystemClock),
        E::from,
        expand,
        move || Box::pin(read_status()),
        move || Box::pin(read_result()),
        None,
    )
}

/// Pull-based progress and result stream for a queued generation bounded by an injectable [`Clock`].
///
/// Mirrors `resultEvents` in `packages/ai/src/generation.ts`: every status poll, every sleep
/// between polls, and the final result fetch are bounded by `poll.timeout` with back-pressure
/// and zero background tasks or channels.
#[cfg(any_queued_media)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn poll_stream_with_clock<R, E, MapProgress, Expand, StatusF, ResultF>(
    started: StartedJob,
    poll: PollOptions,
    clock: Arc<dyn Clock>,
    map_progress: MapProgress,
    expand: Expand,
    read_status: StatusF,
    read_result: ResultF,
    cancel: Option<BoxCancelFn>,
) -> Pin<Box<dyn Stream<Item = Result<E>> + Send>>
where
    R: Send + 'static,
    E: Send + 'static,
    MapProgress: Fn(ProgressEvent) -> E + Send + 'static,
    Expand: FnOnce(R) -> Vec<E> + Send + 'static,
    StatusF: FnMut() -> BoxFuture<'static, Result<JobStatus>> + Send + 'static,
    ResultF: FnOnce() -> BoxFuture<'static, Result<R>> + Send + 'static,
{
    let started_at = clock.monotonic_ms();
    let initial = match PollPhase::from_initial(&started.status) {
        PollPhase::PollStatus => PollStreamState::StartCheck,
        PollPhase::SleepUntilNextPoll => PollStreamState::StartSleep,
        PollPhase::FetchResult => PollStreamState::StartFetch,
    };
    let cancel_guard = CancelOnDrop::new(cancel, clock.clone(), started.status.is_terminal());
    Box::pin(PollStream {
        id: started.id,
        poll,
        started_at,
        clock,
        read_status: Box::new(read_status),
        read_result: Some(Box::new(read_result)),
        map_progress: Box::new(map_progress),
        expand: Some(Box::new(expand)),
        cancel_guard,
        state: initial,
    })
}

#[cfg(any_queued_media)]
enum PollStreamState<R, E> {
    StartCheck,
    Checking {
        fut: BoxFuture<'static, Result<JobStatus>>,
        deadline: Option<BoxFuture<'static, ()>>,
    },
    StartSleep,
    Sleeping(BoxFuture<'static, ()>),
    StartFetch,
    FetchingResult {
        fut: BoxFuture<'static, Result<R>>,
        deadline: Option<BoxFuture<'static, ()>>,
    },
    Draining(VecDeque<E>),
    Done,
}

#[cfg(any_queued_media)]
type BoxStatusFn = Box<dyn FnMut() -> BoxFuture<'static, Result<JobStatus>> + Send>;
#[cfg(any_queued_media)]
type BoxResultFn<R> = Box<dyn FnOnce() -> BoxFuture<'static, Result<R>> + Send>;
#[cfg(any_queued_media)]
type BoxProgressFn<E> = Box<dyn Fn(ProgressEvent) -> E + Send>;
#[cfg(any_queued_media)]
type BoxExpandFn<R, E> = Box<dyn FnOnce(R) -> Vec<E> + Send>;

#[cfg(any_queued_media)]
struct PollStream<R, E> {
    id: String,
    poll: PollOptions,
    started_at: u64,
    clock: Arc<dyn Clock>,
    read_status: BoxStatusFn,
    read_result: Option<BoxResultFn<R>>,
    map_progress: BoxProgressFn<E>,
    expand: Option<BoxExpandFn<R, E>>,
    cancel_guard: CancelOnDrop,
    state: PollStreamState<R, E>,
}

#[cfg(any_queued_media)]
impl<R, E> Unpin for PollStream<R, E> {}

#[cfg(any_queued_media)]
fn arm_deadline(
    id: &str,
    timeout: Duration,
    started_at: u64,
    clock: &Arc<dyn Clock>,
) -> Result<Option<BoxFuture<'static, ()>>> {
    let remaining = remaining_timeout(id, timeout, started_at, clock)?;
    Ok(clock.deadline_sleep(remaining))
}

#[cfg(any_queued_media)]
impl<R: Send + 'static, E: Send + 'static> Stream for PollStream<R, E> {
    type Item = Result<E>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            match &mut this.state {
                PollStreamState::Done => return Poll::Ready(None),
                PollStreamState::Draining(queue) => {
                    if let Some(ev) = queue.pop_front() {
                        return Poll::Ready(Some(Ok(ev)));
                    }
                    this.state = PollStreamState::Done;
                    return Poll::Ready(None);
                }
                PollStreamState::StartCheck => {
                    if let Err(err) =
                        remaining_timeout(&this.id, this.poll.timeout, this.started_at, &this.clock)
                    {
                        this.cancel_guard.disarm();
                        this.state = PollStreamState::Done;
                        return Poll::Ready(Some(Err(err)));
                    }
                    let fut = (this.read_status)();
                    this.state = PollStreamState::Checking {
                        fut,
                        deadline: None,
                    };
                }
                PollStreamState::Checking { fut, deadline } => match fut.as_mut().poll(cx) {
                    Poll::Ready(Ok(JobStatus::Running(running))) => {
                        let ev = (this.map_progress)(ProgressEvent {
                            id: this.id.clone(),
                            progress: running.progress,
                            window: running.window,
                            total_windows: running.total_windows,
                            rendered_seconds: running.rendered_seconds,
                            eta_seconds: running.eta_seconds,
                            phase: running.phase,
                            refine_step: running.refine_step,
                            refine_total: running.refine_total,
                            preview_urls: running.preview_urls,
                        });
                        this.state = PollStreamState::StartSleep;
                        return Poll::Ready(Some(Ok(ev)));
                    }
                    Poll::Ready(Ok(
                        JobStatus::Completed
                        | JobStatus::Failed { .. }
                        | JobStatus::Cancelled
                        | JobStatus::Expired,
                    )) => {
                        this.cancel_guard.disarm();
                        this.state = PollStreamState::StartFetch;
                    }
                    Poll::Ready(Err(err)) => {
                        this.cancel_guard.disarm();
                        this.state = PollStreamState::Done;
                        return Poll::Ready(Some(Err(err)));
                    }
                    Poll::Pending => {
                        if deadline.is_none() {
                            match arm_deadline(
                                &this.id,
                                this.poll.timeout,
                                this.started_at,
                                &this.clock,
                            ) {
                                Ok(sleep) => *deadline = sleep,
                                Err(err) => {
                                    this.cancel_guard.disarm();
                                    this.state = PollStreamState::Done;
                                    return Poll::Ready(Some(Err(err)));
                                }
                            }
                        }
                        if let Some(sleep) = deadline
                            && sleep.as_mut().poll(cx).is_ready()
                        {
                            this.cancel_guard.disarm();
                            this.state = PollStreamState::Done;
                            return Poll::Ready(Some(Err(poll_timeout_error(
                                &this.id,
                                this.poll.timeout,
                            ))));
                        }
                        return Poll::Pending;
                    }
                },
                PollStreamState::StartSleep => {
                    let remaining = match remaining_timeout(
                        &this.id,
                        this.poll.timeout,
                        this.started_at,
                        &this.clock,
                    ) {
                        Ok(r) if !r.is_zero() => r,
                        _ => {
                            this.cancel_guard.disarm();
                            this.state = PollStreamState::Done;
                            return Poll::Ready(Some(Err(poll_timeout_error(
                                &this.id,
                                this.poll.timeout,
                            ))));
                        }
                    };
                    let delay = this.poll.interval.min(remaining);
                    if delay.is_zero() {
                        this.state = PollStreamState::StartCheck;
                    } else {
                        let sleep = this.clock.sleep(delay);
                        this.state = PollStreamState::Sleeping(sleep);
                    }
                }
                PollStreamState::Sleeping(sleep) => match sleep.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(()) => {
                        let elapsed = Duration::from_millis(
                            this.clock.monotonic_ms().saturating_sub(this.started_at),
                        );
                        if elapsed >= this.poll.timeout {
                            this.cancel_guard.disarm();
                            this.state = PollStreamState::Done;
                            return Poll::Ready(Some(Err(poll_timeout_error(
                                &this.id,
                                this.poll.timeout,
                            ))));
                        }
                        this.state = PollStreamState::StartCheck;
                    }
                },
                PollStreamState::StartFetch => {
                    if let Err(err) =
                        remaining_timeout(&this.id, this.poll.timeout, this.started_at, &this.clock)
                    {
                        this.state = PollStreamState::Done;
                        return Poll::Ready(Some(Err(err)));
                    }
                    let Some(read_result) = this.read_result.take() else {
                        this.state = PollStreamState::Done;
                        return Poll::Ready(None);
                    };
                    let fut = read_result();
                    this.state = PollStreamState::FetchingResult {
                        fut,
                        deadline: None,
                    };
                }
                PollStreamState::FetchingResult { fut, deadline } => match fut.as_mut().poll(cx) {
                    Poll::Ready(Ok(result)) => {
                        let events = this
                            .expand
                            .take()
                            .map(|f| VecDeque::from(f(result)))
                            .unwrap_or_default();
                        this.state = PollStreamState::Draining(events);
                    }
                    Poll::Ready(Err(err)) => {
                        this.state = PollStreamState::Done;
                        return Poll::Ready(Some(Err(err)));
                    }
                    Poll::Pending => {
                        if deadline.is_none() {
                            match arm_deadline(
                                &this.id,
                                this.poll.timeout,
                                this.started_at,
                                &this.clock,
                            ) {
                                Ok(sleep) => *deadline = sleep,
                                Err(err) => {
                                    this.state = PollStreamState::Done;
                                    return Poll::Ready(Some(Err(err)));
                                }
                            }
                        }
                        if let Some(sleep) = deadline
                            && sleep.as_mut().poll(cx).is_ready()
                        {
                            this.state = PollStreamState::Done;
                            return Poll::Ready(Some(Err(poll_timeout_error(
                                &this.id,
                                this.poll.timeout,
                            ))));
                        }
                        return Poll::Pending;
                    }
                },
            }
        }
    }
}

#[cfg(any_queued_media)]
fn remaining_timeout(
    id: &str,
    timeout: Duration,
    started_at: u64,
    clock: &Arc<dyn Clock>,
) -> Result<Duration> {
    if timeout.is_zero() {
        return Ok(Duration::ZERO);
    }
    let elapsed = Duration::from_millis(clock.monotonic_ms().saturating_sub(started_at));
    if elapsed >= timeout {
        return Err(poll_timeout_error(id, timeout));
    }
    Ok(timeout.saturating_sub(elapsed))
}

#[cfg(any_queued_media)]
async fn run_within_deadline<T>(
    fut: impl Future<Output = Result<T>>,
    id: &str,
    timeout: Duration,
    started_at: u64,
    clock: &Arc<dyn Clock>,
) -> Result<T> {
    let remaining = remaining_timeout(id, timeout, started_at, clock)?;
    match clock.deadline_sleep(remaining) {
        Some(sleep) => {
            tokio::select! {
                biased;
                res = fut => res,
                () = sleep => Err(poll_timeout_error(id, timeout)),
            }
        }
        None => fut.await,
    }
}

#[cfg(any_queued_media)]
async fn sleep_within_deadline(
    interval: Duration,
    id: &str,
    timeout: Duration,
    started_at: u64,
    clock: &Arc<dyn Clock>,
) -> Result<()> {
    let remaining = remaining_timeout(id, timeout, started_at, clock)?;
    if remaining.is_zero() {
        return Err(poll_timeout_error(id, timeout));
    }
    let delay = interval.min(remaining);
    if !delay.is_zero() {
        clock.sleep(delay).await;
    }
    let elapsed = Duration::from_millis(clock.monotonic_ms().saturating_sub(started_at));
    if elapsed >= timeout {
        return Err(poll_timeout_error(id, timeout));
    }
    Ok(())
}

#[cfg(any_queued_media)]
fn ceil_duration_ms(duration: Duration) -> u64 {
    if duration.is_zero() {
        return 0;
    }
    let nanos = duration.as_nanos();
    nanos.div_ceil(1_000_000).min(u64::MAX as u128) as u64
}

#[cfg(any_queued_media)]
pub(crate) fn poll_timeout_error(id: &str, timeout: Duration) -> AiError {
    let ms = ceil_duration_ms(timeout);
    AiError::new(
        AiErrorReason::Timeout {
            scope: Some(TimeoutScope::Poll),
            timeout: Some(std::time::Duration::from_millis(ms)),
            operation: None,
            url: None,
        },
        format!("Generation {id} did not finish within {ms}ms"),
    )
}

#[cfg(all(test, feature = "transcription"))]
mod poll_unit_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use futures_util::StreamExt;

    use super::*;
    use crate::media::transcription::TranscriptionEvent;

    #[tokio::test(start_paused = true)]
    async fn polling_running_to_completed_and_already_completed() {
        let polls = Arc::new(AtomicUsize::new(0));
        let p = polls.clone();
        let res = poll_wait(
            StartedJob {
                id: "gen_1".into(),
                status: JobStatus::running(),
            },
            PollOptions::new().interval(Duration::from_secs(1)),
            move || {
                let n = p.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    if n < 3 {
                        Ok(JobStatus::from(JobProgress {
                            progress: Some(n as f64 / 3.0),
                            ..JobProgress::default()
                        }))
                    } else {
                        Ok(JobStatus::Completed)
                    }
                }
            },
            || async { Ok::<_, AiError>("done") },
        )
        .await
        .unwrap();
        assert_eq!(res, "done");
        assert_eq!(polls.load(Ordering::SeqCst), 3);

        // Already completed skips polling altogether.
        let skipped = Arc::new(AtomicUsize::new(0));
        let s = skipped.clone();
        let res2 = poll_wait(
            StartedJob {
                id: "gen_2".into(),
                status: JobStatus::Completed,
            },
            PollOptions::default(),
            move || {
                s.fetch_add(1, Ordering::SeqCst);
                async { Ok(JobStatus::Completed) }
            },
            || async { Ok::<_, AiError>("instant") },
        )
        .await
        .unwrap();
        assert_eq!(res2, "instant");
        assert_eq!(skipped.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn polling_timeout_and_sub_millisecond_timeout_non_retryable() {
        let polls = Arc::new(AtomicUsize::new(0));
        let p = polls.clone();
        let err = poll_wait(
            StartedJob {
                id: "gen_1".into(),
                status: JobStatus::running(),
            },
            PollOptions::new()
                .interval(Duration::from_secs(1))
                .timeout(Duration::from_secs(5)),
            move || {
                p.fetch_add(1, Ordering::SeqCst);
                async { Ok(JobStatus::running()) }
            },
            || async { Ok::<_, AiError>("never") },
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::Timeout {
                scope: Some(TimeoutScope::Poll),
                timeout: Some(d),
                ..
            } if *d == Duration::from_millis(5000)
        ));
        assert!(err.message().contains("gen_1"));
        assert!(!err.is_retryable());
        assert!(polls.load(Ordering::SeqCst) > 1);

        // Sub-millisecond timeout rounds up to 1ms.
        let sub_err = poll_wait(
            StartedJob {
                id: "gen_sub".into(),
                status: JobStatus::running(),
            },
            PollOptions::new()
                .interval(Duration::from_secs(1))
                .timeout(Duration::from_micros(500)),
            || async { Ok(JobStatus::running()) },
            || async { Ok::<_, AiError>("never") },
        )
        .await
        .unwrap_err();
        assert!(matches!(
            sub_err.reason(),
            AiErrorReason::Timeout {
                scope: Some(TimeoutScope::Poll),
                timeout: Some(d),
                ..
            } if *d == Duration::from_millis(1)
        ));
        assert!(!sub_err.is_retryable());
    }

    #[tokio::test(start_paused = true)]
    async fn poll_stream_emits_progress_handles_hang_and_long_interval() {
        // 1. Progress events followed by expanded result
        let polls = Arc::new(AtomicUsize::new(0));
        let p = polls.clone();
        let mut s = poll_stream(
            StartedJob {
                id: "gen_1".into(),
                status: JobStatus::running(),
            },
            PollOptions::new().interval(Duration::from_secs(1)),
            |r: String| vec![TranscriptionEvent::TextDelta { text: r }],
            move || {
                let n = p.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    if n < 3 {
                        Ok(JobStatus::from(JobProgress {
                            progress: Some(n as f64 / 3.0),
                            ..JobProgress::default()
                        }))
                    } else {
                        Ok(JobStatus::Completed)
                    }
                }
            },
            || async { Ok::<_, AiError>("done".to_owned()) },
        );
        let mut collected = Vec::new();
        while let Some(ev) = s.next().await {
            collected.push(ev.unwrap());
        }
        assert_eq!(
            collected,
            vec![
                TranscriptionEvent::GenerationProgress(ProgressEvent {
                    id: "gen_1".into(),
                    progress: Some(1.0 / 3.0),
                    ..ProgressEvent::default()
                }),
                TranscriptionEvent::GenerationProgress(ProgressEvent {
                    id: "gen_1".into(),
                    progress: Some(2.0 / 3.0),
                    ..ProgressEvent::default()
                }),
                TranscriptionEvent::TextDelta {
                    text: "done".into(),
                },
            ]
        );

        // 2. Hanging status poll still fails at deadline
        let mut s_hang = poll_stream(
            StartedJob {
                id: "gen_hang".into(),
                status: JobStatus::running(),
            },
            PollOptions::new()
                .interval(Duration::from_secs(1))
                .timeout(Duration::from_secs(5)),
            |r: String| vec![TranscriptionEvent::TextDelta { text: r }],
            || async {
                futures_util::future::pending::<()>().await;
                Ok(JobStatus::Completed)
            },
            || async { Ok::<_, AiError>("never".to_owned()) },
        );
        let err = s_hang.next().await.unwrap().unwrap_err();
        assert!(matches!(
            err.reason(),
            AiErrorReason::Timeout {
                scope: Some(TimeoutScope::Poll),
                ..
            }
        ));

        // 3. Interval (30s) longer than timeout (10s) fails at deadline after 1 poll
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let mut s_long = poll_stream(
            StartedJob {
                id: "gen_long".into(),
                status: JobStatus::running(),
            },
            PollOptions::new()
                .interval(Duration::from_secs(30))
                .timeout(Duration::from_secs(10)),
            |r: String| vec![TranscriptionEvent::TextDelta { text: r }],
            move || {
                c.fetch_add(1, Ordering::SeqCst);
                async { Ok(JobStatus::running()) }
            },
            || async { Ok::<_, AiError>("never".to_owned()) },
        );
        let _first_progress = s_long.next().await.unwrap().unwrap();
        let err_long = s_long.next().await.unwrap().unwrap_err();
        assert!(matches!(err_long.reason(), AiErrorReason::Timeout { .. }));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn poll_wait_surfaces_route_failure_and_abort_drops_cleanly() {
        let polls = Arc::new(AtomicUsize::new(0));
        let p = polls.clone();
        let err = poll_wait(
            StartedJob {
                id: "gen_fail".into(),
                status: JobStatus::running(),
            },
            PollOptions::new().interval(Duration::from_secs(1)),
            move || {
                let n = p.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    if n == 1 {
                        Ok(JobStatus::from(JobProgress {
                            progress: Some(0.5),
                            ..JobProgress::default()
                        }))
                    } else {
                        Ok(JobStatus::Failed {
                            error: AiError::invalid_output("test", "Generation ended failed", None),
                        })
                    }
                }
            },
            || async {
                Err::<String, _>(AiError::invalid_output(
                    "test",
                    "Generation ended failed",
                    None,
                ))
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
        assert!(err.message().contains("Generation ended failed"));

        // Aborting a hung poll via `tokio::select!` / drop terminates cleanly without blocking.
        let started = StartedJob {
            id: "gen_abort".into(),
            status: JobStatus::running(),
        };
        let aborted = tokio::select! {
            _ = poll_wait(
                started,
                PollOptions::new().interval(Duration::from_secs(10)),
                || async {
                    futures_util::future::pending::<()>().await;
                    Ok(JobStatus::Completed)
                },
                || async { Ok::<_, AiError>("never") },
            ) => false,
            _ = tokio::time::sleep(Duration::from_millis(5)) => true,
        };
        assert!(aborted);
    }

    #[tokio::test(start_paused = true)]
    async fn poll_stream_forwards_rich_progress_fields_and_omits_unset_on_serde() {
        let polls = Arc::new(AtomicUsize::new(0));
        let p = polls.clone();
        let mut s = poll_stream(
            StartedJob {
                id: "gen_rich".into(),
                status: JobStatus::running(),
            },
            PollOptions::new().interval(Duration::from_secs(1)),
            |r: String| vec![TranscriptionEvent::TextDelta { text: r }],
            move || {
                let n = p.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    if n == 1 {
                        Ok(JobStatus::from(JobProgress {
                            progress: Some(0.5),
                            window: Some(2),
                            total_windows: Some(4),
                            rendered_seconds: Some(6.5),
                            eta_seconds: Some(7.0),
                            queue_position: Some(1),
                            queue_wait_seconds: Some(2.0),
                            phase: Some("refining".into()),
                            step: Some(3),
                            total_steps: Some(6),
                            refine_step: Some(1),
                            refine_total: Some(2),
                            preview_urls: Some(vec!["https://example.test/p1.mp4".into()]),
                        }))
                    } else {
                        Ok(JobStatus::Completed)
                    }
                }
            },
            || async { Ok::<_, AiError>("done".to_owned()) },
        );
        let first = s.next().await.unwrap().unwrap();
        let expected = ProgressEvent {
            id: "gen_rich".into(),
            progress: Some(0.5),
            window: Some(2),
            total_windows: Some(4),
            rendered_seconds: Some(6.5),
            eta_seconds: Some(7.0),
            phase: Some("refining".into()),
            refine_step: Some(1),
            refine_total: Some(2),
            preview_urls: Some(vec!["https://example.test/p1.mp4".into()]),
        };
        assert_eq!(first, TranscriptionEvent::GenerationProgress(expected));

        let minimal = ProgressEvent {
            id: "gen_min".into(),
            ..ProgressEvent::default()
        };
        assert_eq!(
            serde_json::to_value(&minimal).unwrap(),
            serde_json::json!({ "id": "gen_min" })
        );
    }
}
