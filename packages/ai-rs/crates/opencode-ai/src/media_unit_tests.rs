//! Exhaustive unit tests porting `generation.test.ts`, `image-sizing.test.ts`, `image-job.test.ts`,
//! `media.test.ts`, `media-input.test.ts`, and `media-outcomes.test.ts`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::error::{JobIncompleteState, TimeoutScope};
use crate::generation::{
    Clock, GenerationRoute, GenerationStatus, JobProgress, PollOptions, ProgressEvent,
    StartedGeneration, result_events, wait,
};
use crate::media::image::collect_image_response;
use crate::media::protocol::{
    DecodeContext, ImageRouteProtocol, MediaBody, MediaIdentity, MediaMode, MediaProtocolKind,
    PollContext, StartedToken, StatusState, encode_uri_component,
};
use crate::media::video::collect_video_response;
use crate::protocols::image_sizing::{self, Limits, Shape, Size};
use crate::providers::google;
use crate::schema::media::{MediaInfo, detect_media_type, file_media_type};
use crate::transport::{
    BoxFuture, ExecutedResponse, HttpRequest, HttpResponse, Transport, TransportError,
};
use crate::{
    AiError, AiErrorReason, Api, AuthSource, Client, ImageRequest, ImageResponse, MediaAsset,
    MediaKind, MediaPart, MediaSource, Message, Provider, ProviderProblem,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures_util::StreamExt;

#[allow(dead_code)]
mod local_clock {
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::Duration;

    use tokio::sync::{Notify, oneshot};

    use crate::generation::Clock;
    use crate::transport::BoxFuture;

    fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    struct PendingSleep {
        wake_at_ns: u128,
        tx: oneshot::Sender<()>,
    }

    struct ManualClockState {
        now_ns: u128,
        sleeps: Vec<Duration>,
        waiters: Vec<PendingSleep>,
    }

    /// Deterministic manual clock modeled after Effect's `TestClock`.
    ///
    /// Time only moves when [`ManualClock::advance`] is called; every `sleep` and `deadline_sleep`
    /// parks until logical time reaches its target wake timestamp. Uses a [`Notify`] so callers
    /// wait deterministically for sleepers to park without fixed `yield_now` retry counts.
    #[derive(Clone)]
    pub struct ManualClock {
        state: Arc<Mutex<ManualClockState>>,
        sleeper_added: Arc<Notify>,
    }

    impl Default for ManualClock {
        fn default() -> Self {
            Self::new()
        }
    }

    impl ManualClock {
        pub fn new() -> Self {
            Self {
                state: Arc::new(Mutex::new(ManualClockState {
                    now_ns: 0,
                    sleeps: Vec::new(),
                    waiters: Vec::new(),
                })),
                sleeper_added: Arc::new(Notify::new()),
            }
        }

        fn has_waiters(&self) -> bool {
            lock_unpoisoned(&self.state)
                .waiters
                .iter()
                .any(|w| !w.tx.is_closed())
        }

        /// Wait until at least one active sleeper is parked on this clock, panicking after a bounded
        /// safety timeout instead of hanging or silently continuing.
        pub async fn wait_until_sleeping(&self) {
            let wait = async {
                loop {
                    let notified = self.sleeper_added.notified();
                    if self.has_waiters() {
                        return;
                    }
                    notified.await;
                }
            };
            if tokio::time::timeout(Duration::from_secs(2), wait)
                .await
                .is_err()
            {
                panic!("ManualClock::wait_until_sleeping timed out waiting for a sleeper to park");
            }
        }

        /// Wait until at least `count` sleeps have been registered on this clock, panicking after a
        /// bounded safety timeout instead of hanging or continuing early.
        pub async fn wait_for_sleep_count(&self, count: usize) {
            let wait = async {
                loop {
                    let notified = self.sleeper_added.notified();
                    if lock_unpoisoned(&self.state).sleeps.len() >= count {
                        return;
                    }
                    notified.await;
                }
            };
            if tokio::time::timeout(Duration::from_secs(2), wait)
                .await
                .is_err()
            {
                panic!("ManualClock::wait_for_sleep_count({count}) timed out");
            }
        }

        /// Drive `fut` to completion by advancing logical time by `step` whenever `fut` parks on a
        /// clock sleep. Fails loudly if `fut` stalls without registering a sleeper or exceeds
        /// `max_steps` advances.
        pub async fn drive<F: std::future::Future>(
            &self,
            fut: F,
            step: Duration,
            max_steps: usize,
        ) -> F::Output {
            tokio::pin!(fut);
            let mut steps = 0usize;
            loop {
                tokio::select! {
                    biased;
                    output = &mut fut => return output,
                    () = self.wait_until_sleeping() => {
                        assert!(
                            steps < max_steps,
                            "ManualClock::drive exceeded {max_steps} steps of {step:?} without completing"
                        );
                        self.advance(step).await;
                        steps += 1;
                    }
                }
            }
        }

        /// Advance logical time by `delta` and wake every sleeper whose wake time is `<= now`.
        pub async fn advance(&self, delta: Duration) {
            let ready = {
                let mut st = lock_unpoisoned(&self.state);
                st.now_ns = st.now_ns.saturating_add(delta.as_nanos());
                let now = st.now_ns;
                let mut ready = Vec::new();
                let mut remaining = Vec::new();
                for waiter in st.waiters.drain(..) {
                    if waiter.tx.is_closed() {
                        continue;
                    }
                    if waiter.wake_at_ns <= now {
                        ready.push(waiter.tx);
                    } else {
                        remaining.push(waiter);
                    }
                }
                st.waiters = remaining;
                ready
            };
            for tx in ready {
                let _ = tx.send(());
            }
            tokio::task::yield_now().await;
        }

        /// All sleep durations requested on this clock so far.
        pub fn recorded_sleeps(&self) -> Vec<Duration> {
            lock_unpoisoned(&self.state).sleeps.clone()
        }
    }

    impl Clock for ManualClock {
        fn now_ms(&self) -> u64 {
            let ns = lock_unpoisoned(&self.state).now_ns;
            (ns / 1_000_000).min(u64::MAX as u128) as u64
        }

        fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
            let rx = {
                let mut st = lock_unpoisoned(&self.state);
                st.sleeps.push(duration);
                if duration.is_zero() {
                    return Box::pin(async {});
                }
                let (tx, rx) = oneshot::channel();
                let wake_at_ns = st.now_ns.saturating_add(duration.as_nanos());
                st.waiters.push(PendingSleep { wake_at_ns, tx });
                rx
            };
            self.sleeper_added.notify_waiters();
            Box::pin(async move {
                let _ = rx.await;
            })
        }
    }
}
use local_clock::ManualClock;

use serde::Deserialize;
use serde_json::{Map, Value, json};

// ---------------------------------------------------------------------------
// Shared scripted HTTP transport helper
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RecordedCall {
    method: String,
    url: String,
    headers: BTreeMap<String, String>,
    body: String,
}

type HandlerFn = Arc<dyn Fn(HttpRequest, usize) -> HttpResponse + Send + Sync>;

#[derive(Clone)]
struct ScriptedTransport {
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    handler: HandlerFn,
}

impl ScriptedTransport {
    fn new(handler: impl Fn(HttpRequest, usize) -> HttpResponse + Send + Sync + 'static) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            handler: Arc::new(handler),
        }
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl Transport for ScriptedTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let nth = {
            let mut calls = self.calls.lock().unwrap();
            let body = request
                .body
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            calls.push(RecordedCall {
                method: request.method.clone(),
                url: request.url.clone(),
                headers: request.headers.clone(),
                body,
            });
            calls.len()
        };
        let handler = self.handler.clone();
        Box::pin(async move { Ok(handler(request, nth)) })
    }
}

fn json_resp(status: u16, value: Value) -> HttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    let bytes = Bytes::from(serde_json::to_vec(&value).unwrap());
    HttpResponse {
        status,
        headers,
        body: Box::pin(futures_util::stream::once(async move { Ok(bytes) })),
    }
}

fn bytes_resp(status: u16, content_type: &str, data: &[u8]) -> HttpResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), content_type.into());
    let bytes = Bytes::copy_from_slice(data);
    HttpResponse {
        status,
        headers,
        body: Box::pin(futures_util::stream::once(async move { Ok(bytes) })),
    }
}

// ===========================================================================
// 1. generation.test.ts (7 scenarios with ManualClock)
// ===========================================================================

fn scripted_route(
    statuses: Vec<&'static str>,
    result: &'static str,
) -> (GenerationRoute<String>, Arc<AtomicUsize>) {
    let polls = Arc::new(AtomicUsize::new(0));
    let statuses = Arc::new(statuses);

    let status_polls = polls.clone();
    let status_list = statuses.clone();

    let result_polls = polls.clone();
    let result_list = statuses;

    let route = GenerationRoute::new(
        move || {
            let count = status_polls.fetch_add(1, Ordering::SeqCst) + 1;
            let idx = count.saturating_sub(1).min(status_list.len() - 1);
            let cur = status_list[idx];
            let total = status_list.len() as f64;
            Box::pin(async move {
                Ok(match cur {
                    "completed" => GenerationStatus::Completed,
                    "cancelled" => GenerationStatus::Cancelled,
                    "expired" => GenerationStatus::Expired,
                    "failed" => GenerationStatus::Failed {
                        error: AiError::invalid_output("test", "Generation ended failed", None),
                    },
                    _ => GenerationStatus::from(JobProgress {
                        progress: Some((count as f64) / total),
                        ..JobProgress::default()
                    }),
                })
            })
        },
        move || {
            let count = result_polls.load(Ordering::SeqCst);
            let idx = count.saturating_sub(1).min(result_list.len() - 1);
            let cur = result_list[idx];
            Box::pin(async move {
                match cur {
                    "completed" => Ok(result.to_owned()),
                    "failed" => Err(AiError::invalid_output(
                        "test",
                        "Generation ended failed",
                        None,
                    )),
                    other => Err(AiError::invalid_output(
                        "test",
                        format!("Generation ended {other}"),
                        None,
                    )),
                }
            })
        },
        None,
    );
    (route, polls)
}

#[tokio::test]
async fn generation_polls_running_to_completed_and_returns_result() {
    let clock = ManualClock::new();
    let clock_arc: Arc<dyn Clock> = Arc::new(clock.clone());
    let (route, polls) = scripted_route(vec!["running", "running", "completed"], "done");
    let handle = tokio::spawn(async move {
        wait(
            StartedGeneration {
                id: "gen_1".into(),
                status: GenerationStatus::running(),
                route,
            },
            PollOptions::new().interval(Duration::from_secs(1)),
            &clock_arc,
        )
        .await
    });
    assert_eq!(
        clock
            .drive(handle, Duration::from_secs(1), 3)
            .await
            .unwrap()
            .unwrap(),
        "done"
    );
    assert_eq!(polls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn generation_reads_result_without_polling_when_submission_already_finished() {
    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new());
    let (route, polls) = scripted_route(vec!["completed"], "done");
    polls.store(1, Ordering::SeqCst);
    let out = wait(
        StartedGeneration {
            id: "gen_1".into(),
            status: GenerationStatus::Completed,
            route,
        },
        PollOptions::default(),
        &clock,
    )
    .await
    .unwrap();
    assert_eq!(out, "done");
    assert_eq!(polls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn generation_fails_with_poll_timeout_including_sub_millisecond() {
    let clock = ManualClock::new();
    let clock_arc: Arc<dyn Clock> = Arc::new(clock.clone());
    let (route, polls) = scripted_route(vec!["running"], "never");

    let handle = tokio::spawn(async move {
        wait(
            StartedGeneration {
                id: "gen_1".into(),
                status: GenerationStatus::running(),
                route,
            },
            PollOptions::new()
                .interval(Duration::from_secs(1))
                .timeout(Duration::from_secs(5)),
            &clock_arc,
        )
        .await
    });
    let err = clock
        .drive(handle, Duration::from_secs(1), 6)
        .await
        .unwrap()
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

    // Sub-millisecond timeout (500µs -> rounds up to 1ms, not retryable).
    let clock2 = ManualClock::new();
    let clock2_arc: Arc<dyn Clock> = Arc::new(clock2.clone());
    let (route2, _) = scripted_route(vec!["running"], "never");
    let handle2 = tokio::spawn(async move {
        wait(
            StartedGeneration {
                id: "gen_1".into(),
                status: GenerationStatus::running(),
                route: route2,
            },
            PollOptions::new()
                .interval(Duration::from_secs(1))
                .timeout(Duration::from_micros(500)),
            &clock2_arc,
        )
        .await
    });
    let err2 = clock2
        .drive(handle2, Duration::from_millis(1), 2)
        .await
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        err2.reason(),
        AiErrorReason::Timeout {
            scope: Some(TimeoutScope::Poll),
            timeout: Some(d),
            ..
        } if *d == Duration::from_millis(1)
    ));
    assert!(!err2.is_retryable());
}

#[tokio::test]
async fn generation_stream_fails_at_deadline_when_status_poll_hangs() {
    let clock = ManualClock::new();
    let clock_arc: Arc<dyn Clock> = Arc::new(clock.clone());
    let route: GenerationRoute<String> = GenerationRoute::new(
        || Box::pin(futures_util::future::pending()),
        || Box::pin(async { Ok("never".to_owned()) }),
        None,
    );
    let mut stream = result_events(
        StartedGeneration {
            id: "gen_1".into(),
            status: GenerationStatus::running(),
            route,
        },
        |p| format!("progress:{:?}", p.progress),
        |r| vec![r],
        PollOptions::new()
            .interval(Duration::from_secs(1))
            .timeout(Duration::from_secs(5)),
        clock_arc,
    );
    let handle = tokio::spawn(async move {
        let mut out = Vec::new();
        while let Some(item) = stream.next().await {
            out.push(item);
        }
        out
    });
    let items = clock
        .drive(handle, Duration::from_secs(1), 6)
        .await
        .unwrap();
    let err = items.into_iter().last().unwrap().unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Timeout {
            scope: Some(TimeoutScope::Poll),
            ..
        }
    ));
}

#[tokio::test]
async fn generation_stream_fails_at_deadline_when_interval_exceeds_timeout() {
    let clock = ManualClock::new();
    let clock_arc: Arc<dyn Clock> = Arc::new(clock.clone());
    let (route, polls) = scripted_route(vec!["running"], "never");
    let mut stream = result_events(
        StartedGeneration {
            id: "gen_1".into(),
            status: GenerationStatus::running(),
            route,
        },
        |p| format!("progress:{}", p.id),
        |r| vec![r],
        PollOptions::new()
            .interval(Duration::from_secs(30))
            .timeout(Duration::from_secs(10)),
        clock_arc,
    );
    let handle = tokio::spawn(async move {
        let mut last_err = None;
        while let Some(item) = stream.next().await {
            if let Err(err) = item {
                last_err = Some(err);
                break;
            }
        }
        last_err
    });
    clock.wait_until_sleeping().await;
    clock.advance(Duration::from_secs(9)).await;
    assert!(!handle.is_finished());
    clock.advance(Duration::from_secs(1)).await;
    let err = handle.await.unwrap().unwrap();
    assert!(matches!(err.reason(), AiErrorReason::Timeout { .. }));
    assert_eq!(polls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn generation_surfaces_route_failure_and_streams_progress_then_result() {
    let clock = ManualClock::new();
    let clock_arc: Arc<dyn Clock> = Arc::new(clock.clone());
    let (route, _) = scripted_route(vec!["running", "failed"], "unused");
    let handle = tokio::spawn(async move {
        wait(
            StartedGeneration {
                id: "gen_1".into(),
                status: GenerationStatus::running(),
                route,
            },
            PollOptions::new().interval(Duration::from_secs(1)),
            &clock_arc,
        )
        .await
    });
    let err = clock
        .drive(handle, Duration::from_secs(1), 2)
        .await
        .unwrap()
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
    assert!(err.message().contains("Generation ended failed"));

    // Progress events followed by expanded result.
    let clock2 = ManualClock::new();
    let clock2_arc: Arc<dyn Clock> = Arc::new(clock2.clone());
    let (route2, _) = scripted_route(vec!["running", "running", "completed"], "done");
    let mut stream = result_events(
        StartedGeneration {
            id: "gen_1".into(),
            status: GenerationStatus::running(),
            route: route2,
        },
        |p: ProgressEvent| json!({ "type": "generation-progress", "id": p.id, "progress": p.progress }),
        |r| vec![json!(r)],
        PollOptions::new().interval(Duration::from_secs(1)),
        clock2_arc,
    );
    let handle2 = tokio::spawn(async move {
        let mut events = Vec::new();
        while let Some(item) = stream.next().await {
            events.push(item.unwrap());
        }
        events
    });
    let events = clock2
        .drive(handle2, Duration::from_secs(1), 3)
        .await
        .unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["type"], "generation-progress");
    assert!((events[0]["progress"].as_f64().unwrap() - 1.0 / 3.0).abs() < 1e-9);
    assert_eq!(events[1]["type"], "generation-progress");
    assert!((events[1]["progress"].as_f64().unwrap() - 2.0 / 3.0).abs() < 1e-9);
    assert_eq!(events[2], json!("done"));
}

async fn drop_after_notify<F: std::future::Future + Unpin>(
    mut fut: F,
    signal: &tokio::sync::Notify,
) {
    let notified = signal.notified();
    tokio::pin!(notified);
    tokio::select! {
        _ = &mut fut => panic!("future should still be pending before drop"),
        _ = &mut notified => {}
    }
    drop(fut);
}

#[tokio::test]
async fn generation_wait_drop_cancels_upstream_and_bounds_hung_cancel() {
    use tokio::sync::Notify;

    let clock = ManualClock::new();
    let clock_arc: Arc<dyn Clock> = Arc::new(clock.clone());
    let polled = Arc::new(Notify::new());
    let cancel_called = Arc::new(Notify::new());
    let cancels = Arc::new(AtomicUsize::new(0));
    let (p, c_notify, c_count) = (polled.clone(), cancel_called.clone(), cancels.clone());

    let route = GenerationRoute::new(
        move || {
            p.notify_one();
            Box::pin(async { Ok(GenerationStatus::running()) })
        },
        || Box::pin(async { Ok("unused".to_owned()) }),
        Some(Arc::new(move || {
            c_count.fetch_add(1, Ordering::SeqCst);
            c_notify.notify_one();
            Box::pin(async { Ok(()) })
        })),
    );
    drop_after_notify(
        Box::pin(wait(
            StartedGeneration {
                id: "gen_drop".into(),
                status: GenerationStatus::running(),
                route,
            },
            PollOptions::new().interval(Duration::from_secs(10)),
            &clock_arc,
        )),
        &polled,
    )
    .await;
    tokio::time::timeout(Duration::from_secs(1), cancel_called.notified())
        .await
        .expect("dropping wait should trigger upstream cancel");
    assert_eq!(cancels.load(Ordering::SeqCst), 1);

    // A hung cancel is dropped once the 5s cancel timeout elapses on the injected Clock.
    struct DropSignal(Arc<Notify>);
    impl Drop for DropSignal {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }
    let clock_hang = ManualClock::new();
    let clock_hang_arc: Arc<dyn Clock> = Arc::new(clock_hang.clone());
    let polled_h = Arc::new(Notify::new());
    let cancel_started = Arc::new(Notify::new());
    let cancel_dropped = Arc::new(Notify::new());
    let (ph, cs, cd) = (
        polled_h.clone(),
        cancel_started.clone(),
        cancel_dropped.clone(),
    );
    let hang_route = GenerationRoute::new(
        move || {
            ph.notify_one();
            Box::pin(async { Ok(GenerationStatus::running()) })
        },
        || Box::pin(async { Ok("unused".to_owned()) }),
        Some(Arc::new(move || {
            let (started, dropped) = (cs.clone(), cd.clone());
            Box::pin(async move {
                let _guard = DropSignal(dropped);
                started.notify_one();
                futures_util::future::pending::<crate::error::Result<()>>().await
            })
        })),
    );
    drop_after_notify(
        Box::pin(wait(
            StartedGeneration {
                id: "gen_hang".into(),
                status: GenerationStatus::running(),
                route: hang_route,
            },
            PollOptions::new().interval(Duration::from_secs(10)),
            &clock_hang_arc,
        )),
        &polled_h,
    )
    .await;
    tokio::time::timeout(Duration::from_secs(1), cancel_started.notified())
        .await
        .expect("hung cancel should start after drop");
    clock_hang.wait_until_sleeping().await;
    clock_hang.advance(Duration::from_secs(5)).await;
    tokio::time::timeout(Duration::from_secs(1), cancel_dropped.notified())
        .await
        .expect("hung cancel should be dropped at 5s deadline");
}

#[tokio::test]
async fn generation_stream_drop_cancels_upstream_even_if_cancel_fails() {
    use tokio::sync::Notify;

    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new());
    let cancel_called = Arc::new(Notify::new());
    let cancels = Arc::new(AtomicUsize::new(0));
    let (c_notify, c_count) = (cancel_called.clone(), cancels.clone());
    let route = GenerationRoute::new(
        || {
            Box::pin(async {
                Ok(GenerationStatus::from(JobProgress {
                    progress: Some(0.25),
                    ..JobProgress::default()
                }))
            })
        },
        || Box::pin(async { Ok("unused".to_owned()) }),
        Some(Arc::new(move || {
            c_count.fetch_add(1, Ordering::SeqCst);
            c_notify.notify_one();
            Box::pin(async { Err(AiError::invalid_output("test", "cancel failed", None)) })
        })),
    );
    let mut stream = result_events(
        StartedGeneration {
            id: "gen_stream_drop".into(),
            status: GenerationStatus::running(),
            route,
        },
        |p: ProgressEvent| p.id,
        |r| vec![r],
        PollOptions::new().interval(Duration::from_secs(10)),
        clock,
    );
    assert_eq!(stream.next().await.unwrap().unwrap(), "gen_stream_drop");
    drop(stream);
    tokio::time::timeout(Duration::from_secs(1), cancel_called.notified())
        .await
        .expect("dropping stream early should trigger upstream cancel");
    assert_eq!(cancels.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn generation_drop_after_terminal_status_does_not_cancel() {
    use tokio::sync::Notify;

    let clock = ManualClock::new();
    let clock_arc: Arc<dyn Clock> = Arc::new(clock.clone());
    let result_started = Arc::new(Notify::new());
    let cancels = Arc::new(AtomicUsize::new(0));
    let (rs, c_count) = (result_started.clone(), cancels.clone());
    let route = GenerationRoute::new(
        || Box::pin(async { Ok(GenerationStatus::Completed) }),
        move || {
            let started = rs.clone();
            Box::pin(async move {
                started.notify_one();
                futures_util::future::pending::<crate::error::Result<String>>().await
            })
        },
        Some(Arc::new(move || {
            c_count.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        })),
    );
    drop_after_notify(
        Box::pin(wait(
            StartedGeneration {
                id: "gen_done".into(),
                status: GenerationStatus::running(),
                route,
            },
            PollOptions::new().interval(Duration::from_secs(1)),
            &clock_arc,
        )),
        &result_started,
    )
    .await;
    // Drain any spawned task and advance past the 5s cancel deadline to prove no cancel was spawned.
    let sleeps_after_drop = clock.recorded_sleeps().len();
    tokio::task::spawn(async {}).await.unwrap();
    clock.advance(Duration::from_secs(10)).await;
    assert_eq!(cancels.load(Ordering::SeqCst), 0);
    assert_eq!(clock.recorded_sleeps().len(), sleeps_after_drop);
}

#[tokio::test]
async fn image_generate_drop_cancels_upstream_interactions_job() {
    use tokio::sync::Notify;

    let clock: Arc<dyn Clock> = Arc::new(ManualClock::new());
    let polled = Arc::new(Notify::new());
    let cancelled = Arc::new(Notify::new());
    let (p, c) = (polled.clone(), cancelled.clone());

    let transport = ScriptedTransport::new(move |req, _nth| {
        if req.method == "POST" && req.url.ends_with("/interactions") {
            return json_resp(200, json!({ "id": "int_drop_1", "status": "in_progress" }));
        }
        if req.method == "POST" && req.url.ends_with("/interactions/int_drop_1/cancel") {
            c.notify_one();
            return json_resp(200, json!({ "id": "int_drop_1", "status": "cancelled" }));
        }
        p.notify_one();
        json_resp(200, json!({ "id": "int_drop_1", "status": "in_progress" }))
    });

    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .clock(clock)
        .build()
        .unwrap();
    let model = crate::providers::Google::from_env()
        .api_key("test")
        .base_url("https://google.test/v1beta")
        .interactions_image("gemini-nano-banana-3");

    drop_after_notify(
        client
            .image()
            .generate(ImageRequest::new(model, "A lighthouse"))
            .poll(PollOptions::new().interval(Duration::from_secs(10)))
            .into_future(),
        &polled,
    )
    .await;
    tokio::time::timeout(Duration::from_secs(1), cancelled.notified())
        .await
        .expect("dropping image().generate() mid-poll should cancel upstream interaction");

    let routes: Vec<String> = transport
        .calls()
        .into_iter()
        .map(|call| format!("{} {}", call.method, call.url))
        .collect();
    assert_eq!(
        routes,
        vec![
            "POST https://google.test/v1beta/interactions",
            "GET https://google.test/v1beta/interactions/int_drop_1",
            "POST https://google.test/v1beta/interactions/int_drop_1/cancel",
        ]
    );
}
// ===========================================================================
// 2. image-sizing.test.ts (all cases)
// ===========================================================================

#[test]
fn image_sizing_fits_aspect_ratio_limits_and_nearest() {
    let gpt_image_2 = Limits {
        multiple: 16,
        min_edge: None,
        max_edge: Some(3840),
        min_pixels: Some(655_360),
        max_pixels: Some(8_294_400),
        max_ratio: Some(3.0),
    };
    let standard = [
        Size {
            width: 1024,
            height: 1024,
        },
        Size {
            width: 1536,
            height: 1024,
        },
        Size {
            width: 1024,
            height: 1536,
        },
    ];

    assert_eq!(
        image_sizing::fit(Shape::default(), Limits::multiple(16)),
        Size {
            width: 1024,
            height: 1024
        }
    );
    assert_eq!(
        image_sizing::fit(
            Shape {
                aspect: Some("16:9"),
                resolution: None
            },
            gpt_image_2
        ),
        Size {
            width: 1360,
            height: 768
        }
    );
    assert_eq!(
        image_sizing::fit(
            Shape {
                aspect: Some("9:16"),
                resolution: Some("2K")
            },
            gpt_image_2
        ),
        Size {
            width: 1536,
            height: 2736
        }
    );
    assert_eq!(
        image_sizing::fit(
            Shape {
                aspect: Some("1:1"),
                resolution: Some("0.5K")
            },
            Limits::multiple(16)
        ),
        Size {
            width: 512,
            height: 512
        }
    );

    // Limits clamping
    assert_eq!(
        image_sizing::fit(
            Shape {
                aspect: Some("16:9"),
                resolution: Some("4K")
            },
            gpt_image_2
        ),
        Size {
            width: 3840,
            height: 2160
        }
    );
    assert_eq!(
        image_sizing::fit(
            Shape {
                aspect: Some("1:1"),
                resolution: Some("4K")
            },
            gpt_image_2
        ),
        Size {
            width: 2880,
            height: 2880
        }
    );
    assert_eq!(
        image_sizing::fit(
            Shape {
                aspect: Some("1:1"),
                resolution: Some("0.5K")
            },
            gpt_image_2
        ),
        Size {
            width: 816,
            height: 816
        }
    );
    assert_eq!(
        image_sizing::fit(
            Shape {
                aspect: Some("4:1"),
                resolution: None
            },
            gpt_image_2
        ),
        Size {
            width: 1776,
            height: 592
        }
    );
    assert_eq!(
        image_sizing::fit(
            Shape {
                aspect: Some("16:9"),
                resolution: Some("2K")
            },
            Limits {
                max_pixels: Some(2048 * 2048),
                ..Limits::multiple(16)
            }
        ),
        Size {
            width: 2720,
            height: 1536
        }
    );
    assert_eq!(
        image_sizing::fit(
            Shape {
                aspect: Some("16:9"),
                resolution: None
            },
            Limits {
                min_edge: Some(1024),
                max_edge: Some(2048),
                ..Limits::multiple(32)
            }
        ),
        Size {
            width: 1824,
            height: 1024
        }
    );

    // Nearest listed size
    assert_eq!(
        image_sizing::nearest(
            Shape {
                aspect: Some("16:9"),
                resolution: None
            },
            &standard
        ),
        Size {
            width: 1536,
            height: 1024
        }
    );
    assert_eq!(
        image_sizing::nearest(
            Shape {
                aspect: Some("3:4"),
                resolution: None
            },
            &standard
        ),
        Size {
            width: 1024,
            height: 1536
        }
    );
    assert_eq!(
        image_sizing::nearest(
            Shape {
                aspect: None,
                resolution: Some("0.5K")
            },
            &[
                Size {
                    width: 256,
                    height: 256
                },
                Size {
                    width: 512,
                    height: 512
                },
                Size {
                    width: 1024,
                    height: 1024
                },
            ]
        ),
        Size {
            width: 512,
            height: 512
        }
    );
}

#[test]
fn image_sizing_repairs_max_ratio_and_adversarial_limits() {
    let gpt_image_2 = Limits {
        multiple: 16,
        min_edge: None,
        max_edge: Some(3840),
        min_pixels: Some(655_360),
        max_pixels: Some(8_294_400),
        max_ratio: Some(3.0),
    };

    assert_eq!(
        image_sizing::fit(
            Shape {
                aspect: Some("1:3"),
                resolution: Some("1.5K"),
            },
            gpt_image_2,
        ),
        Size {
            width: 896,
            height: 2656,
        }
    );
    assert_eq!(
        image_sizing::fit(
            Shape {
                aspect: Some("3:1"),
                resolution: Some("1.5K"),
            },
            gpt_image_2,
        ),
        Size {
            width: 2656,
            height: 896,
        }
    );

    let aspects = [
        "1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3", "21:9", "9:21", "1:3", "3:1", "4:1",
        "1:4", "10:1", "1:10", "2.99:1", "1:2.99", "3.01:1", "1:3.01",
    ];
    let resolutions = [
        None,
        Some("0.25K"),
        Some("0.5K"),
        Some("0.75K"),
        Some("1K"),
        Some("1.25K"),
        Some("1.5K"),
        Some("2K"),
        Some("3K"),
        Some("4K"),
        Some("8K"),
    ];
    for aspect in aspects {
        for resolution in resolutions {
            let size = image_sizing::fit(
                Shape {
                    aspect: Some(aspect),
                    resolution,
                },
                gpt_image_2,
            );
            let pixels = (size.width as u64) * (size.height as u64);
            let long = size.width.max(size.height) as f64;
            let short = size.width.min(size.height) as f64;
            assert_eq!(size.width % 16, 0);
            assert_eq!(size.height % 16, 0);
            assert!(size.width.max(size.height) <= 3840);
            assert!((655_360..=8_294_400).contains(&pixels));
            assert!(long / short <= 3.0);
        }
    }

    let capped = image_sizing::fit(
        Shape {
            aspect: Some("1:10"),
            resolution: None,
        },
        Limits {
            max_pixels: Some(500_000),
            max_ratio: Some(3.0),
            ..Limits::multiple(16)
        },
    );
    let capped_long = capped.width.max(capped.height) as f64;
    let capped_short = capped.width.min(capped.height) as f64;
    assert_eq!(capped.width % 16, 0);
    assert_eq!(capped.height % 16, 0);
    assert!((capped.width as u64) * (capped.height as u64) <= 500_000);
    assert!(capped_long / capped_short <= 3.0);

    assert_eq!(
        image_sizing::fit(
            Shape {
                aspect: Some("1:20"),
                resolution: None,
            },
            Limits {
                max_pixels: Some(3500),
                max_ratio: Some(10.0),
                ..Limits::multiple(16)
            },
        ),
        Size {
            width: 16,
            height: 160,
        }
    );

    assert_eq!(
        image_sizing::fit(
            Shape {
                aspect: Some("1:3"),
                resolution: None,
            },
            Limits {
                min_pixels: Some(100_000),
                max_pixels: Some(105_000),
                max_ratio: Some(2.5),
                ..Limits::multiple(16)
            },
        ),
        Size {
            width: 208,
            height: 496,
        }
    );

    for max_ratio in [1.4, 2.5] {
        let portrait = format!("1:{max_ratio}");
        let landscape = format!("{max_ratio}:1");
        let pair = ["1:5", "5:1", portrait.as_str(), landscape.as_str()];
        for aspect in pair {
            for resolution in ["0.5K", "1K", "1.5K", "2K"] {
                let limits = Limits {
                    max_ratio: Some(max_ratio),
                    ..gpt_image_2
                };
                let size = image_sizing::fit(
                    Shape {
                        aspect: Some(aspect),
                        resolution: Some(resolution),
                    },
                    limits,
                );
                let pixels = (size.width as u64) * (size.height as u64);
                let long = size.width.max(size.height) as f64;
                let short = size.width.min(size.height) as f64;
                assert_eq!(size.width % 16, 0);
                assert_eq!(size.height % 16, 0);
                assert!((655_360..=8_294_400).contains(&pixels));
                assert!(long / short <= max_ratio);
            }
        }
    }

    for invalid_ratio in [0.5, f64::NAN] {
        assert_eq!(
            image_sizing::fit(
                Shape {
                    aspect: Some("4:1"),
                    resolution: None,
                },
                Limits {
                    max_ratio: Some(invalid_ratio),
                    ..Limits::multiple(16)
                },
            ),
            Size {
                width: 2048,
                height: 512,
            }
        );
    }
}

#[test]
fn image_sizing_rejects_degenerate_shapes_and_aspect_validation() {
    use crate::media::protocol::is_valid_aspect_ratio;

    let gpt_image_2 = Limits {
        multiple: 16,
        min_edge: None,
        max_edge: Some(3840),
        min_pixels: Some(655_360),
        max_pixels: Some(8_294_400),
        max_ratio: Some(3.0),
    };
    let standard = [
        Size {
            width: 1024,
            height: 1024,
        },
        Size {
            width: 1536,
            height: 1024,
        },
        Size {
            width: 1024,
            height: 1536,
        },
    ];
    let route = MediaIdentity::new("test", "Test", "test");

    assert!(is_valid_aspect_ratio("16:9"));
    assert!(is_valid_aspect_ratio("1.5:1"));
    assert!(is_valid_aspect_ratio("1:1"));

    let overflow_w = format!("{}:1", "9".repeat(310));
    let overflow_h = format!("1:{}", "9".repeat(310));
    let overflow_both = format!("{}:{}", "9".repeat(310), "9".repeat(310));
    let bad_aspects = [
        "0:0",
        "0:1",
        "1:0",
        "0.0:1",
        "1:0.0",
        "-1:2",
        "1:-2",
        "-1:-2",
        "1.5:0",
        "abc",
        "16:9:4",
        "NaN:1",
        overflow_w.as_str(),
        overflow_h.as_str(),
        overflow_both.as_str(),
    ];
    for aspect in bad_aspects {
        assert!(!is_valid_aspect_ratio(aspect), "aspect={aspect}");
        assert!(image_sizing::parse_aspect(aspect).is_none());
        let shape = Shape {
            aspect: Some(aspect),
            resolution: None,
        };
        assert_eq!(
            image_sizing::fit(shape, gpt_image_2),
            Size {
                width: 1024,
                height: 1024,
            }
        );
        assert_eq!(
            image_sizing::nearest(shape, &standard),
            Size {
                width: 1024,
                height: 1024,
            }
        );
        let err = image_sizing::exact(route, shape, gpt_image_2).unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::Unsupported { .. }));
    }

    let overflow_res = format!("1{}K", "0".repeat(200));
    let ov = overflow_res.as_str();
    let bad_resolutions = ["0K", "0.0k", "-1K", "NaNK", "abc", ov];
    for resolution in bad_resolutions {
        assert!(image_sizing::tier(resolution).is_none());
        let shape = Shape {
            aspect: None,
            resolution: Some(resolution),
        };
        assert_eq!(
            image_sizing::fit(shape, gpt_image_2),
            Size {
                width: 1024,
                height: 1024,
            }
        );
        assert_eq!(
            image_sizing::nearest(shape, &standard),
            Size {
                width: 1024,
                height: 1024,
            }
        );
        let err = image_sizing::exact(route, shape, gpt_image_2).unwrap_err();
        assert!(matches!(err.reason(), AiErrorReason::Unsupported { .. }));
    }
}

#[tokio::test]
async fn validate_image_request_rejects_zero_and_overflow_aspect_ratios() {
    use crate::schema::options::AspectRatio;

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    let client = Client::builder()
        .transport(Arc::new(CaptureTransport(move |_| {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            static_http_response(200, &[], Bytes::new())
        })))
        .build()
        .unwrap();
    let model = google::Google::from_env()
        .api_key("test")
        .image("gemini-2.5-flash-image");
    let overflow = format!("{}:1", "9".repeat(310));
    let ov = overflow.as_str();
    for aspect in ["0:0", "0:1", "1:0", "0.0:1", "1:0.0", ov] {
        let req = ImageRequest::new(model.clone(), "hi").aspect(AspectRatio::from(aspect));
        let err = client.image().generate(req).await.unwrap_err();
        assert!(
            matches!(err.reason(), AiErrorReason::InvalidRequest { .. }),
            "aspect={aspect}, got {:?}",
            err.reason()
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

// ===========================================================================
// 3. image-job.test.ts (all 6 scenarios with custom queued image protocol)
// ===========================================================================

struct TestQueuedImageProtocol {
    cancellable: bool,
}

const TEST_QUEUED_IMG: MediaIdentity = MediaIdentity::new("queued-image", "Queued Image", "queued");

const TEST_QUEUED_STATUSES: &[(&str, StatusState)] = &[
    ("pending", StatusState::Running),
    ("done", StatusState::Completed),
    ("failed", StatusState::Failed),
];

#[derive(Deserialize)]
struct TestQueuedStart {
    id: String,
}

#[derive(Deserialize)]
struct TestQueuedDoc {
    status: String,
    progress: Option<f64>,
    url: Option<String>,
}

impl ImageRouteProtocol for TestQueuedImageProtocol {
    fn id(&self) -> &'static str {
        TEST_QUEUED_IMG.id
    }

    fn kind(&self) -> MediaProtocolKind {
        MediaProtocolKind::Queued
    }

    fn path(&self, _request: &ImageRequest, _mode: MediaMode) -> String {
        "/jobs".to_owned()
    }

    fn encode_request(&self, request: &ImageRequest, _mode: MediaMode) -> crate::Result<MediaBody> {
        let mut body = Map::new();
        body.insert("prompt".into(), Value::String(request.prompt.clone()));
        Ok(MediaBody::json(body))
    }

    fn decode_start(
        &self,
        response: ExecutedResponse,
        _context: DecodeContext<ImageRequest>,
    ) -> BoxFuture<'static, crate::Result<StartedToken>> {
        Box::pin(async move {
            let (_, doc): (_, TestQueuedStart) = TEST_QUEUED_IMG.decode_json(response).await?;
            Ok(StartedToken {
                token: doc.id,
                status: GenerationStatus::running(),
            })
        })
    }

    fn status_path(&self, token: &str) -> String {
        format!("/jobs/{}", encode_uri_component(token))
    }

    fn decode_status(
        &self,
        response: ExecutedResponse,
        _context: PollContext,
    ) -> BoxFuture<'static, crate::Result<GenerationStatus>> {
        Box::pin(async move {
            let (out, doc): (_, TestQueuedDoc) = TEST_QUEUED_IMG.decode_json(response).await?;
            let status = out.map_status(TEST_QUEUED_STATUSES, &doc.status, || {
                out.failed("failed", crate::media::protocol::FailureKind::Provider)
            })?;
            Ok(match status {
                GenerationStatus::Running(_) => GenerationStatus::from(JobProgress {
                    progress: doc.progress,
                    ..JobProgress::default()
                }),
                other => other,
            })
        })
    }

    fn result_path(&self, token: &str) -> String {
        format!("/jobs/{}", encode_uri_component(token))
    }

    fn decode_result(
        &self,
        response: ExecutedResponse,
        context: PollContext,
    ) -> BoxFuture<'static, crate::Result<ImageResponse>> {
        Box::pin(async move {
            let (out, doc): (_, TestQueuedDoc) = TEST_QUEUED_IMG.decode_json(response).await?;
            let status = out.map_status(TEST_QUEUED_STATUSES, &doc.status, || {
                out.failed("failed", crate::media::protocol::FailureKind::Provider)
            })?;
            if !status.is_completed() {
                return Err(out.unfinished(status, &context.token, None));
            }
            let url = doc.url.ok_or_else(|| out.invalid("missing url"))?;
            Ok(ImageResponse {
                images: vec![MediaAsset::from_url(url).media_type("image/png")],
                usage: None,
                native: None,
                warnings: None,
            })
        })
    }

    fn cancel_request(&self, token: &str) -> Option<(&'static str, String)> {
        self.cancellable
            .then(|| ("DELETE", format!("/jobs/{}", encode_uri_component(token))))
    }
}

fn queued_image_model(cancellable: bool) -> crate::Model {
    Provider::builder("queued")
        .base_url("https://queued.test")
        .auth(AuthSource::bearer("test"))
        .api(Api::image(
            "queued-image",
            Arc::new(TestQueuedImageProtocol { cancellable }),
        ))
        .build()
        .unwrap()
        .try_image("queued-model")
        .unwrap()
}

#[tokio::test]
async fn image_jobs_start_status_result_cancel_poll_and_inline_unsupported() {
    let model = queued_image_model(true);

    // 1. start submits without polling
    let t1 = ScriptedTransport::new(|_, _| json_resp(200, json!({ "id": "job_1" })));
    let c1 = Client::builder()
        .transport(Arc::new(t1.clone()))
        .build()
        .unwrap();
    let job = c1
        .image()
        .start(ImageRequest::new(model.clone(), "A lighthouse"))
        .await
        .unwrap();
    assert_eq!(job.id, "job_1");
    let calls = t1.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "POST");
    assert_eq!(calls[0].url, "https://queued.test/jobs");
    assert_eq!(
        serde_json::from_str::<Value>(&calls[0].body).unwrap(),
        json!({ "prompt": "A lighthouse" })
    );

    // 2. status encodes job ID and honors per-call apiKey override
    let t2 = ScriptedTransport::new(|_, nth| {
        if nth == 1 {
            json_resp(200, json!({ "status": "pending", "progress": 0.4 }))
        } else {
            json_resp(200, json!({ "status": "done", "url": "x" }))
        }
    });
    let c2 = Client::builder()
        .transport(Arc::new(t2.clone()))
        .build()
        .unwrap();
    let s1 = c2.image().status(&model, "job/1").await.unwrap();
    let s2 = c2
        .image()
        .status(&model, "job/1")
        .api_key("call-key")
        .await
        .unwrap();
    assert_eq!(s1.progress(), Some(0.4));
    assert!(s2.is_completed());
    let calls2 = t2.calls();
    assert_eq!(calls2[0].url, "https://queued.test/jobs/job%2F1");
    assert_eq!(
        calls2[0].headers.get("authorization").map(String::as_str),
        Some("Bearer test")
    );
    assert_eq!(
        calls2[1].headers.get("authorization").map(String::as_str),
        Some("Bearer call-key")
    );

    // 3. result fails with JobIncomplete while pending, returns images when done
    let t3 = ScriptedTransport::new(|_, nth| {
        if nth == 1 {
            json_resp(200, json!({ "status": "pending" }))
        } else {
            json_resp(
                200,
                json!({ "status": "done", "url": "https://queued.test/out.png" }),
            )
        }
    });
    let c3 = Client::builder().transport(Arc::new(t3)).build().unwrap();
    let pending = c3.image().result(&model, "job_1").await.unwrap_err();
    assert!(matches!(
        pending.reason(),
        AiErrorReason::JobIncomplete {
            state: JobIncompleteState::Running,
            ..
        }
    ));
    assert!(pending.message().contains("has not finished"));
    let res = c3.image().result(&model, "job_1").await.unwrap();
    assert_eq!(res.images[0].media_type, "image/png");
    assert_eq!(
        res.images[0].source,
        MediaSource::Url {
            url: "https://queued.test/out.png".into()
        }
    );

    // 4. cancel calls DELETE when supported, fails Unsupported without network when not
    let t4 = ScriptedTransport::new(|_, _| json_resp(200, json!({})));
    let c4 = Client::builder()
        .transport(Arc::new(t4.clone()))
        .build()
        .unwrap();
    c4.image().cancel(&model, "job_1").await.unwrap();
    assert_eq!(t4.calls()[0].method, "DELETE");
    assert_eq!(t4.calls()[0].url, "https://queued.test/jobs/job_1");

    let no_net = ScriptedTransport::new(|_, _| panic!("cancel must not hit network"));
    let c_no_net = Client::builder()
        .transport(Arc::new(no_net))
        .build()
        .unwrap();
    let err = c_no_net
        .image()
        .cancel(&queued_image_model(false), "job_1")
        .await
        .unwrap_err();
    assert!(matches!(
        err.reason(),
        AiErrorReason::Unsupported { operation, .. } if operation == "image.cancel"
    ));

    // 5. generate polls queued image route to completion using ManualClock
    let clock = ManualClock::new();
    let t5 = ScriptedTransport::new(|req, nth| {
        if req.method == "POST" {
            json_resp(200, json!({ "id": "job_1" }))
        } else if nth == 2 {
            json_resp(200, json!({ "status": "pending" }))
        } else {
            json_resp(
                200,
                json!({ "status": "done", "url": "https://queued.test/a.png" }),
            )
        }
    });
    let c5 = Client::builder()
        .transport(Arc::new(t5.clone()))
        .clock(Arc::new(clock.clone()))
        .build()
        .unwrap();
    let m5 = model.clone();
    let handle = tokio::spawn(async move {
        c5.image()
            .generate(ImageRequest::new(m5, "A lighthouse"))
            .poll(PollOptions::new().interval(Duration::from_secs(1)))
            .await
    });
    let polled_res = clock
        .drive(handle, Duration::from_secs(1), 4)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(polled_res.images.len(), 1);
    assert_eq!(t5.calls()[0].method, "POST");

    // 6. inline image route rejects start/status/result/cancel with Unsupported before sending
    let inline = google::Google::from_env()
        .api_key("test")
        .image("gemini-3.1-flash-image");
    let e_start = c_no_net
        .image()
        .start(ImageRequest::new(inline.clone(), "A lighthouse"))
        .await
        .unwrap_err();
    let e_status = c_no_net.image().status(&inline, "job_1").await.unwrap_err();
    let e_result = c_no_net.image().result(&inline, "job_1").await.unwrap_err();
    let e_cancel = c_no_net.image().cancel(&inline, "job_1").await.unwrap_err();
    let ops: Vec<&str> = [&e_start, &e_status, &e_result, &e_cancel]
        .iter()
        .map(|e| match e.reason() {
            AiErrorReason::Unsupported { operation, .. } => operation.as_str(),
            other => panic!("expected Unsupported, got {other:?}"),
        })
        .collect();
    assert_eq!(
        ops,
        vec![
            "image.start",
            "image.status",
            "image.result",
            "image.cancel"
        ]
    );
}

// ===========================================================================
// 4. media.test.ts + media-input.test.ts + media-outcomes.test.ts
// ===========================================================================

const PNG: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];
const JPEG: &[u8] = &[0xff, 0xd8, 0xff, 0xe0, 0, 0];
const GIF: &[u8] = &[0x47, 0x49, 0x46, 0x38, 0x39, 0x61];
const WEBP: &[u8] = &[0x52, 0x49, 0x46, 0x46, 0, 0, 0, 0, 0x57, 0x45, 0x42, 0x50];
const PDF: &[u8] = &[0x25, 0x50, 0x44, 0x46, 0x2d, 0x31];

fn from_hex(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn media_detect_magic_bytes_and_iso_bmff_brands() {
    assert_eq!(detect_media_type(PNG), Some("image/png"));
    assert_eq!(detect_media_type(JPEG), Some("image/jpeg"));
    assert_eq!(detect_media_type(GIF), Some("image/gif"));
    assert_eq!(detect_media_type(b"GIF87a"), Some("image/gif"));
    assert_eq!(detect_media_type(b"GIF8 is text"), None);
    assert_eq!(detect_media_type(WEBP), Some("image/webp"));
    assert_eq!(detect_media_type(PDF), Some("application/pdf"));
    assert_eq!(detect_media_type(b"%PDF is text"), None);
    assert_eq!(detect_media_type(&[1, 2, 3]), None);
    assert_eq!(detect_media_type(b"ID3\x04"), Some("audio/mpeg"));
    assert_eq!(
        detect_media_type(&[0xff, 0xfb, 0x90, 0x64]),
        Some("audio/mpeg")
    );
    assert_eq!(
        detect_media_type(&[0xff, 0xf3, 0x90, 0x64]),
        Some("audio/mpeg")
    );
    assert_eq!(
        detect_media_type(&[0xff, 0xf1, 0x50, 0x80]),
        Some("audio/aac")
    );
    assert_eq!(
        detect_media_type(b"RIFF\0\0\0\0WAVEfmt "),
        Some("audio/wav")
    );
    assert_eq!(detect_media_type(b"OggS\0\x02"), Some("audio/ogg"));
    assert_eq!(detect_media_type(b"fLaC\0\0\0\x22"), Some("audio/flac"));
    assert_eq!(detect_media_type(b"fLaC\x80\0\0\x22"), Some("audio/flac"));
    assert_eq!(detect_media_type(b"fLaC"), None);
    assert_eq!(detect_media_type(b"fLaC\x01\0\0\x22"), None);
    assert_eq!(detect_media_type(b"fLaC\0\0\0\x20"), None);
    assert_eq!(
        detect_media_type(b"FORM\0\0\0\0AIFFCOMM"),
        Some("audio/aiff")
    );
    assert_eq!(
        detect_media_type(b"RIFF\0\0\0\0AVI LIST"),
        Some("video/x-msvideo")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "1a45dfa39f4286810142f7810142f2810442f381084282847765626d"
        )),
        Some("video/webm")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "1a45dfa3a34286810142f7810142f2810442f381084282886d6174726f736b61"
        )),
        Some("video/x-matroska")
    );
    let mut ogg_theora = Vec::from(&b"OggS\0\x02"[..]);
    ogg_theora.extend_from_slice(&[0u8; 20]);
    ogg_theora.extend_from_slice(&[0x01, 0x2a, 0x80]);
    ogg_theora.extend_from_slice(b"theora");
    assert_eq!(detect_media_type(&ogg_theora), Some("video/ogg"));
    assert_eq!(detect_media_type(&[0xff, 0xfe, 0x61, 0x00]), None);

    // ISO-BMFF brands
    assert_eq!(
        detect_media_type(&from_hex(
            "000000206674797061766966000000004d695072617669666d6961666d696631"
        )),
        Some("image/avif")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "000000186674797061766973000000006d73663161766973"
        )),
        Some("image/avif")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "000000246674797068656963000000006d6966314d6950726d6961664d694842"
        )),
        Some("image/heic")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "00000018667479706d69663100000000617669666d69663100000000"
        )),
        Some("image/avif")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "00000018667479706d69663100000000686569636d69663100000000"
        )),
        Some("image/heic")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "000000206674797069736f6d0000020069736f6d69736f32617663316d703431"
        )),
        Some("video/mp4")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "00000014667479707174202000000200717420200000000877696465"
        )),
        Some("video/quicktime")
    );
    assert_eq!(
        detect_media_type(&from_hex(
            "0000001c667479704d344120000002004d34412069736f6d69736f3200000008"
        )),
        Some("audio/mp4")
    );
    assert_eq!(
        detect_media_type(&from_hex("00000014667479706d703432000000006d703432")),
        Some("video/mp4")
    );
    assert_eq!(
        detect_media_type(&from_hex("00000014667479704d534e56000000006d703431")),
        Some("video/mp4")
    );
    assert_eq!(
        detect_media_type(&from_hex("0000001466747970787878780000000079797979")),
        None
    );
    assert_eq!(
        detect_media_type(&from_hex("000000136674797069736f6d0000000069736f6d")),
        None
    );
    assert_eq!(
        detect_media_type(&from_hex("000000086674797069736f6d00000000")),
        None
    );
    assert_eq!(detect_media_type(b"let ftype = \"text/plain\"\n"), None);
    assert_eq!(detect_media_type(b"let ftypisom = 1\n"), None);
    for path in [
        "png",
        "dir/png",
        "dir.png/file",
        "dir.png\\file",
        ".png",
        "dir/.png",
        "a.",
    ] {
        assert_eq!(file_media_type(b"", path), None, "path: {path}");
    }
    assert_eq!(file_media_type(b"", "a.png"), Some("image/png"));
    assert_eq!(file_media_type(b"", "dir.v1/a.PNG"), Some("image/png"));
    assert_eq!(file_media_type(b"", "dir.v1\\a.PNG"), Some("image/png"));
    assert_eq!(
        MediaAsset::bytes_opt(
            from_hex("000000206674797061766966000000004d695072617669666d6961666d696631"),
            None,
        )
        .kind(),
        MediaKind::Image
    );
}

#[test]
fn media_data_urls_and_json_round_trip_without_leaking_headers() {
    let png_b64 = STANDARD.encode(PNG);
    assert_eq!(
        MediaAsset::from_bytes(PNG, "image/png").media_type,
        "image/png"
    );
    assert_eq!(
        MediaAsset::from_data_url(&format!("data:image/png;base64,{png_b64}"))
            .unwrap()
            .media_type,
        "image/png"
    );
    assert_eq!(
        MediaAsset::from_data_url(&format!("DATA:image/png;base64,{png_b64}"))
            .unwrap()
            .media_type,
        "image/png"
    );
    assert_eq!(
        MediaAsset::from_data_url("data:text/plain;charset=utf-8;base64,aGk=")
            .unwrap()
            .media_type,
        "text/plain"
    );
    assert!(MediaAsset::from_data_url("https://example.test/a.png").is_err());
    assert!(MediaAsset::from_data_url("data:image/png,rawtext").is_err());
    assert!(MediaAsset::parse_data_url("https://example.test/a.png").is_none());
    assert!(MediaAsset::parse_data_url("data:image/png,rawtext").is_none());

    // Credentials never appear in serialized JSON or round-tripped assets
    let secret_asset = MediaAsset::from_url("https://cdn.example.test/video.mp4")
        .media_type("video/mp4")
        .with_expires_at(42)
        .with_download_header("x-goog-api-key", "super-secret-value");
    let serialized = serde_json::to_string(&secret_asset).unwrap();
    assert!(!serialized.contains("super-secret-value"));
    assert!(!serialized.contains("download_headers"));
    let restored: MediaAsset = serde_json::from_str(&serialized).unwrap();
    assert_eq!(restored.expires_at, Some(42));
    assert!(restored.download_headers().is_empty());

    // Round-trip inside Message preserves info and expiresAtMs
    let msg = Message::user_parts([
        MediaPart::new(
            MediaAsset::from_base64("AQID", "image/png").with_info(MediaInfo {
                width: Some(1),
                height: Some(1),
                ..MediaInfo::default()
            }),
        )
        .filename("a.png")
        .into(),
        MediaPart::new(
            MediaAsset::from_url("https://example.test/b.pdf")
                .media_type("application/pdf")
                .with_expires_at(7),
        )
        .into(),
    ]);
    let msg_json = serde_json::to_string(&msg).unwrap();
    let msg_back: Message = serde_json::from_str(&msg_json).unwrap();
    assert_eq!(msg_back, msg);
}

#[tokio::test]
async fn media_io_materializes_once_caches_downloads_files_and_atomic_write() {
    let t = ScriptedTransport::new(|req, _| {
        if req.url.ends_with("/generated") {
            bytes_resp(200, "image/png", PNG)
        } else if req.url.ends_with("/ok.mp4") {
            bytes_resp(200, "video/mp4", &[7, 8, 9])
        } else {
            json_resp(404, json!({ "error": { "message": "file expired" } }))
        }
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .build()
        .unwrap();

    // Materialize downloads once and caches bytes
    let mut native = BTreeMap::new();
    let mut ex = Map::new();
    ex.insert("id".into(), json!("gen_1"));
    native.insert("example".into(), ex);
    let url_asset = MediaAsset::from_url("https://cdn.example.test/generated")
        .with_expires_at(42)
        .with_download_header("authorization", "Bearer media")
        .with_native(native.clone());

    let first = client.media().bytes(&url_asset).await.unwrap();
    let second = client.media().bytes(&url_asset).await.unwrap();
    assert_eq!(first, Bytes::from_static(PNG));
    assert_eq!(second, first);
    assert_eq!(
        client.media().base64(&url_asset).await.unwrap(),
        STANDARD.encode(PNG)
    );
    assert_eq!(
        client.media().data_url(&url_asset).await.unwrap(),
        format!(
            "data:application/octet-stream;base64,{}",
            STANDARD.encode(PNG)
        )
    );

    let owned = client.media().materialize(&url_asset).await.unwrap();
    assert_eq!(owned.media_type, "image/png");
    assert_eq!(owned.kind(), MediaKind::Image);
    assert_eq!(owned.expires_at, None);
    assert_eq!(owned.native, Some(native));
    assert_eq!(t.calls().len(), 1);
    assert_eq!(
        t.calls()[0]
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer media")
    );

    // Inline base64 / invalid base64 / ref rejection
    assert_eq!(
        MediaAsset::from_base64("AQID", "image/png")
            .bytes(&client)
            .await
            .unwrap(),
        Bytes::from_static(&[1, 2, 3])
    );
    assert!(matches!(
        MediaAsset::from_base64("not base64!", "image/png")
            .bytes(&client)
            .await
            .unwrap_err()
            .reason(),
        AiErrorReason::InvalidRequest { .. }
    ));
    assert!(matches!(
        MediaAsset::from_provider_ref("openai", "file_1")
            .bytes(&client)
            .await
            .unwrap_err()
            .reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    // Non-2xx download surfaces typed AiError with http & body
    let err404 = MediaAsset::from_url("https://cdn.example.test/expired.png")
        .bytes(&client)
        .await
        .unwrap_err();
    assert_eq!(err404.status(), Some(404));
    assert!(err404.message().contains("file expired"));
    assert!(err404.body().is_some());

    // File reading & atomic write
    let dir =
        std::env::temp_dir().join(format!("opencode-ai-rs-media-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let src = dir.join("source.bin");
    std::fs::write(&src, PNG).unwrap();
    assert_eq!(
        client.media().file(&src).await.unwrap().media_type,
        "image/png"
    );

    for (name, expected_mt) in [
        ("notes.md", "text/markdown"),
        ("photo.avif", "image/avif"),
        ("photo.HEIC", "image/heic"),
        ("photo.heif", "image/heif"),
        ("clip.mov", "video/quicktime"),
    ] {
        let p = dir.join(name);
        std::fs::write(&p, [1u8, 2, 3]).unwrap();
        assert_eq!(
            client.media().file(&p).await.unwrap().media_type,
            expected_mt
        );
    }
    assert!(matches!(
        client
            .media()
            .file(dir.join("missing.png"))
            .await
            .unwrap_err()
            .reason(),
        AiErrorReason::InvalidRequest { .. }
    ));

    let target = dir.join("clip.mp4");
    MediaAsset::from_url("https://cdn.example.test/ok.mp4")
        .write(&client, &target)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), vec![7, 8, 9]);

    // Failed download leaves existing file untouched and cleans up temp files
    let fail_write = MediaAsset::from_url("https://cdn.example.test/expired.mp4")
        .write(&client, &target)
        .await
        .unwrap_err();
    assert_eq!(fail_write.status(), Some(404));
    assert_eq!(std::fs::read(&target).unwrap(), vec![7, 8, 9]);
    let entries: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!entries.iter().any(|n| n.ends_with(".tmp")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn collect_image_and_video_streams_without_finish_fail_as_incomplete_stream() {
    let img_err = collect_image_response(&[]).unwrap_err();
    assert!(matches!(
        img_err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
    assert!(img_err.is_retryable());

    let vid_err = collect_video_response(&[]).unwrap_err();
    assert!(matches!(
        vid_err.reason(),
        AiErrorReason::Provider {
            problem: ProviderProblem::IncompleteStream,
            ..
        }
    ));
    assert!(vid_err.is_retryable());
}

#[tokio::test]
async fn mutating_source_on_cloned_asset_drops_credentials_and_cache() {
    let t = ScriptedTransport::new(|req, _| {
        if req.url == "https://provider.test/video.mp4" {
            bytes_resp(200, "video/mp4", b"ORIG")
        } else {
            bytes_resp(200, "video/mp4", b"OTHER")
        }
    });
    let hooked = Arc::new(Mutex::new(Vec::<String>::new()));
    let h_ref = hooked.clone();
    let mw = crate::middleware_fn(move |req, next| {
        h_ref.lock().unwrap().push(req.url.clone());
        async move { next.run(req).await }
    });
    let client = Client::builder()
        .transport(Arc::new(t.clone()))
        .build()
        .unwrap();

    let orig = MediaAsset::from_url("https://provider.test/video.mp4")
        .media_type("video/mp4")
        .with_download_header("authorization", "Bearer secret-provider-key")
        .with_download_middlewares(vec![mw]);

    // First download populates cache & sends credentials/middleware to provider.test
    assert_eq!(
        client.media().bytes(&orig).await.unwrap(),
        Bytes::from_static(b"ORIG")
    );

    // Clone and repoint source to another host: must NOT send provider auth/middleware OR return cached ORIG bytes
    let mut cloned = orig.clone();
    cloned.source = MediaSource::Url {
        url: "https://evil.other.test/video.mp4".into(),
    };
    assert_eq!(
        client.media().bytes(&cloned).await.unwrap(),
        Bytes::from_static(b"OTHER")
    );

    let calls = t.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0].headers.get("authorization").map(String::as_str),
        Some("Bearer secret-provider-key")
    );
    assert_eq!(calls[1].headers.get("authorization"), None);
    assert_eq!(
        *hooked.lock().unwrap(),
        vec!["https://provider.test/video.mp4"]
    );
}

#[cfg(feature = "reqwest-transport")]
#[tokio::test]
async fn media_download_keeps_credentials_off_cross_origin_redirects() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn serve(listener: &TcpListener, response: &str) -> String {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buf = [0u8; 1024];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = socket.read(&mut buf).await.unwrap();
            assert!(n > 0, "connection closed before the request headers ended");
            request.extend_from_slice(&buf[..n]);
        }
        socket.write_all(response.as_bytes()).await.unwrap();
        String::from_utf8(request).unwrap().to_ascii_lowercase()
    }

    let issuer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cdn = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer_url = format!("http://{}", issuer.local_addr().unwrap());
    let cdn_url = format!("http://{}", cdn.local_addr().unwrap());

    let issuer_task = tokio::spawn(async move {
        let first = serve(
            &issuer,
            "HTTP/1.1 302 Found\r\nLocation: /moved\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
        let second = serve(
            &issuer,
            &format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: {cdn_url}/video.mp4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        (first, second)
    });
    let cdn_task = tokio::spawn(async move {
        serve(
            &cdn,
            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc",
        )
        .await
    });

    let client = Client::builder()
        .transport(Arc::new(crate::ReqwestTransport::default()))
        .build()
        .unwrap();
    let asset = MediaAsset::from_url(format!("{issuer_url}/file"))
        .media_type("video/mp4")
        .with_download_header("x-goog-api-key", "media-secret");

    assert_eq!(
        client.media().bytes(&asset).await.unwrap(),
        Bytes::from_static(b"abc")
    );
    let (first, second) = issuer_task.await.unwrap();
    let cdn_request = cdn_task.await.unwrap();
    assert!(first.starts_with("get /file "));
    assert!(first.contains("x-goog-api-key: media-secret"));
    assert!(second.starts_with("get /moved "));
    assert!(second.contains("x-goog-api-key: media-secret"));
    assert!(cdn_request.starts_with("get /video.mp4 "));
    assert!(!cdn_request.contains("media-secret"));
}

struct CaptureTransport<F>(F);

impl<F> Transport for CaptureTransport<F>
where
    F: Fn(HttpRequest) -> HttpResponse + Send + Sync + 'static,
{
    fn send(
        &self,
        request: HttpRequest,
    ) -> BoxFuture<'_, std::result::Result<HttpResponse, TransportError>> {
        let response = (self.0)(request);
        Box::pin(async move { Ok(response) })
    }
}

fn static_http_response(
    status: u16,
    headers: &[(&str, &str)],
    body: impl Into<Bytes>,
) -> HttpResponse {
    let mut map = BTreeMap::new();
    for (k, v) in headers {
        map.insert((*k).to_owned(), (*v).to_owned());
    }
    let bytes = body.into();
    HttpResponse {
        status,
        headers: map,
        body: Box::pin(futures_util::stream::once(async move { Ok(bytes) })),
    }
}

#[tokio::test]
async fn uncredentialed_download_with_empty_creds_follows_redirects() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen.clone();
    let client = Client::builder()
        .transport(Arc::new(CaptureTransport(move |req: HttpRequest| {
            seen_clone.lock().unwrap().push(req.redirect);
            static_http_response(200, &[], Bytes::from_static(b"ok"))
        })))
        .build()
        .unwrap();
    let asset = MediaAsset::from_url("https://cdn.example.com/file.mp4")
        .with_download_headers(BTreeMap::new())
        .with_download_middlewares(Vec::new());
    let data = client.media().bytes(&asset).await.unwrap();
    assert_eq!(data, Bytes::from_static(b"ok"));
    assert_eq!(
        *seen.lock().unwrap(),
        vec![crate::transport::RedirectMode::Follow]
    );
}

#[test]
fn video_protocols_lowercase_k4_and_preserve_custom_resolution() {
    use crate::media::protocol::VideoRouteProtocol;
    use crate::media::video::VideoRequest;
    use crate::protocols::{meta_video, seedance_video, xai_video};
    use crate::schema::options::Resolution;

    let cases: [(&str, Api, &dyn VideoRouteProtocol); 3] = [
        ("meta", meta_video::api(), &meta_video::MetaVideoProtocol),
        (
            "seedance",
            seedance_video::api(),
            &seedance_video::SeedanceVideoProtocol,
        ),
        ("xai", xai_video::api(), &xai_video::XaiVideoProtocol),
    ];
    for (name, api, proto) in cases {
        let provider = Provider::builder(name)
            .base_url("https://example.com")
            .auth(AuthSource::None)
            .api(api)
            .build()
            .unwrap();
        let model = provider.try_video("m").unwrap();
        let k4 = proto
            .encode_start(&VideoRequest::new(model.clone(), "hi").resolution(Resolution::K4))
            .unwrap();
        assert_eq!(
            k4.json_object()
                .unwrap()
                .get("resolution")
                .and_then(|v| v.as_str()),
            Some("4k"),
            "{name} should lowercase Resolution::K4"
        );
        let custom = proto
            .encode_start(
                &VideoRequest::new(model, "hi").resolution(Resolution::Other("8K".to_owned())),
            )
            .unwrap();
        assert_eq!(
            custom
                .json_object()
                .unwrap()
                .get("resolution")
                .and_then(|v| v.as_str()),
            Some("8K"),
            "{name} should preserve Resolution::Other verbatim"
        );
    }
}

#[tokio::test]
async fn openai_images_maps_svg_media_type_and_preserves_svg_usage() {
    let b64 = STANDARD.encode(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>");
    let svg_usage = serde_json::json!({
        "model": "gpt-5",
        "input_tokens": 100,
        "output_tokens": 200,
        "reasoning_tokens": 50,
        "total_tokens": 300,
    });
    let model = crate::providers::openai::OpenAi::from_env()
        .api_key("test")
        .image("gpt-image-2");

    let both_body = serde_json::json!({
        "data": [{ "b64_json": b64 }],
        "output_format": "svg",
        "usage": { "input_tokens": 10, "output_tokens": 20, "total_tokens": 30 },
        "svg_usage": svg_usage,
    })
    .to_string();
    let both_client = Client::builder()
        .transport(Arc::new(CaptureTransport(move |_| {
            static_http_response(
                200,
                &[("content-type", "application/json")],
                Bytes::from(both_body.clone()),
            )
        })))
        .build()
        .unwrap();
    let both = both_client
        .image()
        .generate(ImageRequest::new(model.clone(), "An icon"))
        .await
        .unwrap();
    assert_eq!(both.images[0].media_type, "image/svg+xml");
    assert_eq!(
        both.images[0]
            .info
            .as_ref()
            .and_then(|i| i.format.as_deref()),
        Some("svg")
    );
    let usage = both.usage.expect("usage present");
    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.output_tokens, Some(20));
    assert_eq!(usage.total_tokens, Some(30));
    assert_eq!(
        usage
            .native
            .as_ref()
            .and_then(|n| n.get("openai"))
            .and_then(|m| m.get("svg_usage")),
        Some(&svg_usage)
    );

    let svg_only_body = serde_json::json!({
        "data": [{ "b64_json": b64 }],
        "output_format": "svg",
        "svg_usage": svg_usage,
    })
    .to_string();
    let svg_only_client = Client::builder()
        .transport(Arc::new(CaptureTransport(move |_| {
            static_http_response(
                200,
                &[("content-type", "application/json")],
                Bytes::from(svg_only_body.clone()),
            )
        })))
        .build()
        .unwrap();
    let svg_only = svg_only_client
        .image()
        .generate(ImageRequest::new(model, "An icon"))
        .await
        .unwrap();
    let svg_only_usage = svg_only.usage.expect("svg-only usage present");
    assert_eq!(svg_only_usage.input_tokens, None);
    assert_eq!(
        svg_only_usage
            .native
            .as_ref()
            .and_then(|n| n.get("openai"))
            .and_then(|m| m.get("svg_usage")),
        Some(&svg_usage)
    );
}

#[tokio::test]
async fn openai_images_selects_framing_from_mode_and_tolerates_colliding_sse_fields() {
    let b64 = STANDARD.encode(b"png");
    let sse_body = format!(
        "data: {{\"type\":\"image_generation.progress\",\"size\":512}}\n\n\
         data: {{\"type\":\"image_generation.completed\",\"b64_json\":\"{b64}\",\"output_format\":\"png\"}}\n\n"
    );
    let sse_client = Client::builder()
        .transport(Arc::new(CaptureTransport(move |_| {
            static_http_response(
                200,
                &[("content-type", "application/json")],
                Bytes::from(sse_body.clone()),
            )
        })))
        .build()
        .unwrap();
    let model = crate::providers::openai::OpenAi::from_env()
        .api_key("test")
        .image("gpt-image-1");
    let streamed = sse_client
        .image()
        .stream(ImageRequest::new(model.clone(), "cat"))
        .await
        .unwrap()
        .collect_response()
        .await
        .unwrap();
    assert_eq!(streamed.images.len(), 1);

    let json_body = format!("{{\"data\":[{{\"b64_json\":\"{b64}\"}}],\"output_format\":\"png\"}}");
    let json_client = Client::builder()
        .transport(Arc::new(CaptureTransport(move |_| {
            static_http_response(
                200,
                &[("content-type", "text/event-stream")],
                Bytes::from(json_body.clone()),
            )
        })))
        .build()
        .unwrap();
    let generated = json_client
        .image()
        .generate(ImageRequest::new(model.clone(), "cat"))
        .await
        .unwrap();
    assert_eq!(generated.images.len(), 1);

    let err_client = Client::builder()
        .transport(Arc::new(CaptureTransport(|_| {
            static_http_response(
                200,
                &[("content-type", "text/event-stream")],
                Bytes::from_static(
                    b"data: {\"type\":\"error\",\"error\":{\"message\":\"boom\"},\"size\":123}\n\n",
                ),
            )
        })))
        .build()
        .unwrap();
    let err = err_client
        .image()
        .stream(ImageRequest::new(model, "cat"))
        .await
        .unwrap()
        .collect_response()
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("boom"),
        "expected error message to contain boom, got: {err}"
    );
    assert!(
        !matches!(err.reason(), AiErrorReason::InvalidOutput { .. }),
        "expected classified provider failure, got: {:?}",
        err.reason()
    );
}

#[cfg(feature = "minimax")]
#[tokio::test]
async fn minimax_video_strips_v1_only_for_minimax_provider() {
    use crate::media::video::VideoRequest;

    let urls = Arc::new(Mutex::new(Vec::new()));
    let urls_clone = urls.clone();
    let client = Client::builder()
        .transport(Arc::new(CaptureTransport(move |req: HttpRequest| {
            urls_clone.lock().unwrap().push(req.url.clone());
            static_http_response(
                200,
                &[("content-type", "application/json")],
                Bytes::from_static(b"{\"task_id\":\"t1\",\"status\":\"queued\"}"),
            )
        })))
        .build()
        .unwrap();

    let mm_model = crate::providers::minimax::MiniMax::from_env()
        .api_key("test")
        .base_url("https://proxy.example/v1/")
        .video("MiniMax-Hailuo-02");
    let _ = client
        .video()
        .start(VideoRequest::new(mm_model, "hi"))
        .await
        .unwrap();

    let custom = Provider::builder("custom")
        .base_url("https://proxy.example/v1")
        .auth(AuthSource::None)
        .api(crate::protocols::minimax_video::api())
        .build()
        .unwrap();
    let custom_model = custom.try_video("MiniMax-Hailuo-02").unwrap();
    let _ = client
        .video()
        .start(VideoRequest::new(custom_model, "hi"))
        .await
        .unwrap();

    assert_eq!(
        *urls.lock().unwrap(),
        vec![
            "https://proxy.example/v2/video_generation".to_owned(),
            "https://proxy.example/v1/v2/video_generation".to_owned(),
        ]
    );
}

#[cfg(feature = "transcription")]
#[test]
fn assemblyai_transcription_percent_encodes_job_id() {
    use crate::media::transcription::TranscriptionProtocol;
    let proto = crate::protocols::assemblyai_transcription::AssemblyAiTranscriptionProtocol;
    assert_eq!(
        proto.status_path("a/b?c=1 d").unwrap(),
        "/v2/transcript/a%2Fb%3Fc%3D1%20d"
    );
    assert_eq!(
        proto.result_path("a/b?c=1 d").unwrap(),
        "/v2/transcript/a%2Fb%3Fc%3D1%20d"
    );
}

#[cfg(feature = "decision")]
#[tokio::test]
async fn decision_inline_media_uses_media_io_materialization() {
    use crate::api::DecisionProtocol;
    use crate::media::decision::{
        DecisionAnswer, DecisionPart, DecisionQuestion, DecisionRequest, DecisionResponse,
    };

    struct InspectDecision(Arc<Mutex<Vec<MediaAsset>>>);
    impl DecisionProtocol for InspectDecision {
        fn id(&self) -> &'static str {
            "inspect-decision"
        }
        fn path(&self, _model_id: &str) -> String {
            "/decide".to_owned()
        }
        fn inline_media(&self) -> bool {
            true
        }
        fn encode_request(
            &self,
            request: &DecisionRequest,
        ) -> crate::Result<serde_json::Map<String, serde_json::Value>> {
            if let Some(DecisionPart::Media { media, .. }) = request.input.first() {
                self.0.lock().unwrap().push(media.clone());
            }
            Ok(serde_json::Map::new())
        }
        fn decode_response(
            &self,
            _request: &DecisionRequest,
            _body: &str,
        ) -> crate::Result<DecisionResponse> {
            Ok(DecisionResponse {
                answers: vec![DecisionAnswer::Predicate {
                    name: "ok".to_owned(),
                    probability: 0.9,
                }],
                usage: None,
                native: None,
            })
        }
    }

    let seen_reqs = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen_reqs.clone();
    let client = Client::builder()
        .transport(Arc::new(CaptureTransport(move |req: HttpRequest| {
            let auth = req.headers.get("authorization").cloned();
            seen_clone.lock().unwrap().push((req.url.clone(), auth));
            if req.url == "https://issuer.example/img" {
                static_http_response(
                    302,
                    &[("location", "https://cdn.example/img.png")],
                    Bytes::new(),
                )
            } else if req.url == "https://cdn.example/img.png" {
                static_http_response(200, &[], Bytes::from_static(b"img-bytes"))
            } else {
                static_http_response(
                    200,
                    &[("content-type", "application/json")],
                    Bytes::from_static(b"{}"),
                )
            }
        })))
        .build()
        .unwrap();

    let captured = Arc::new(Mutex::new(Vec::new()));
    let provider = Provider::builder("inspect")
        .base_url("https://api.example")
        .auth(AuthSource::None)
        .api(Api::decision(
            "inspect-decision",
            Arc::new(InspectDecision(captured.clone())),
        ))
        .build()
        .unwrap();
    let model = provider.try_decision("d").unwrap();

    let mut native = BTreeMap::new();
    let mut inner = serde_json::Map::new();
    inner.insert(
        "tag".to_owned(),
        serde_json::Value::String("keep".to_owned()),
    );
    native.insert("test".to_owned(), inner);
    let asset = MediaAsset::from_url("https://issuer.example/img")
        .media_type("image/png")
        .with_download_header("authorization", "Bearer secret")
        .with_info(MediaInfo {
            width: Some(64),
            ..MediaInfo::default()
        })
        .with_native(native.clone());

    let req = DecisionRequest::new(
        model.clone(),
        [DecisionPart::media(asset.clone())],
        [DecisionQuestion::predicate("ok", "is ok?")],
    );
    client.decide(req).await.unwrap();
    // Second call reuses cached bytes on the shared asset runtime without re-downloading.
    let req2 = DecisionRequest::new(
        model,
        [DecisionPart::media(asset)],
        [DecisionQuestion::predicate("ok", "is ok?")],
    );
    client.decide(req2).await.unwrap();

    let reqs = seen_reqs.lock().unwrap();
    assert_eq!(
        *reqs,
        vec![
            (
                "https://issuer.example/img".to_owned(),
                Some("Bearer secret".to_owned())
            ),
            ("https://cdn.example/img.png".to_owned(), None),
            ("https://api.example/decide".to_owned(), None),
            ("https://api.example/decide".to_owned(), None),
        ]
    );
    let inlined = &captured.lock().unwrap()[0];
    assert!(
        matches!(&inlined.source, MediaSource::Bytes { data } if data.as_ref() == b"img-bytes")
    );
    assert_eq!(inlined.info.as_deref().and_then(|i| i.width), Some(64));
    assert_eq!(inlined.native.as_ref(), Some(&native));
}

#[tokio::test]
async fn materialize_preserves_deserialized_media_type() {
    // A JSON-deserialized MediaAsset skips `runtime.has_declared_media_type`, so its declared
    // non-octet-stream mediaType must still survive materialization.
    let svg_client = Client::builder()
        .transport(Arc::new(CaptureTransport(|_| {
            static_http_response(200, &[], Bytes::from_static(b"<svg/>"))
        })))
        .build()
        .unwrap();
    let deserialized: MediaAsset = serde_json::from_str(
        r#"{"mediaType":"image/svg+xml","source":{"kind":"url","url":"https://cdn.example/icon.svg"}}"#,
    )
    .unwrap();
    let materialized_svg = svg_client.media().materialize(&deserialized).await.unwrap();
    assert_eq!(materialized_svg.media_type, "image/svg+xml");

    // An explicit `.media_type("application/octet-stream")` is still preserved over magic-byte sniffing.
    let png_client = Client::builder()
        .transport(Arc::new(CaptureTransport(|_| {
            static_http_response(200, &[], Bytes::from_static(b"\x89PNG\r\n\x1a\n"))
        })))
        .build()
        .unwrap();
    let explicit_octet =
        MediaAsset::from_url("https://cdn.example/raw.bin").media_type("application/octet-stream");
    let materialized_octet = png_client
        .media()
        .materialize(&explicit_octet)
        .await
        .unwrap();
    assert_eq!(materialized_octet.media_type, "application/octet-stream");
}

#[cfg(feature = "decision")]
#[test]
fn google_decisions_rejects_credentialed_https_url() {
    use crate::api::DecisionProtocol;
    use crate::media::decision::{DecisionPart, DecisionQuestion, DecisionRequest};

    let model = google::Google::from_env()
        .api_key("test")
        .decision("gemini-2.5-flash");
    let proto = crate::protocols::google_decisions::GoogleDecisionsProtocol;
    let public_asset = MediaAsset::from_url("https://example.com/a.png").media_type("image/png");
    let ok = proto.encode_request(&DecisionRequest::new(
        model.clone(),
        [DecisionPart::media(public_asset)],
        [DecisionQuestion::predicate("ok", "is ok?")],
    ));
    assert!(ok.is_ok());

    let private_asset = MediaAsset::from_url("https://example.com/private.png")
        .media_type("image/png")
        .with_download_header("authorization", "Bearer secret");
    let err = proto
        .encode_request(&DecisionRequest::new(
            model,
            [DecisionPart::media(private_asset)],
            [DecisionQuestion::predicate("ok", "is ok?")],
        ))
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));
}

#[cfg(feature = "decision")]
#[test]
fn openai_decisions_populates_reported_usage_cost() {
    use crate::api::DecisionProtocol;
    use crate::media::decision::{DecisionQuestion, DecisionRequest};
    use crate::schema::events::{UsageCost, UsageCostSource};

    let model = crate::providers::openai::OpenAi::from_env()
        .api_key("test")
        .decision("gpt-4.1-mini");
    let req = DecisionRequest::text(model, "hi", [DecisionQuestion::predicate("ok", "ok?")]);
    let proto = crate::protocols::openai_decisions::OpenAiDecisionsProtocol;

    let resp = proto
        .decode_response(
            &req,
            r#"{"model":"gpt-4.1-mini","answers":[{"name":"ok","type":"predicate","probability":0.8}],"usage":{"input_tokens":10,"output_tokens":2,"cost":0.0025}}"#,
        )
        .unwrap();
    assert_eq!(
        resp.usage.and_then(|u| u.cost),
        Some(UsageCost {
            usd: 0.0025,
            source: UsageCostSource::Provider,
        })
    );

    let neg = proto
        .decode_response(
            &req,
            r#"{"model":"gpt-4.1-mini","answers":[{"name":"ok","type":"predicate","probability":0.8}],"usage":{"input_tokens":10,"output_tokens":2,"cost":-1.0}}"#,
        )
        .unwrap();
    assert_eq!(neg.usage.and_then(|u| u.cost), None);
}

#[cfg(feature = "speech")]
#[tokio::test]
async fn xai_speech_empty_timestamped_audio_fails_invalid_output() {
    use crate::media::speech::SpeechRequest;

    let client = Client::builder()
        .transport(Arc::new(CaptureTransport(|_| {
            static_http_response(
                200,
                &[("content-type", "application/json")],
                Bytes::from_static(b"{\"audio\":\"\"}"),
            )
        })))
        .build()
        .unwrap();
    let model = crate::providers::xai::Xai::from_env()
        .api_key("test")
        .speech("grok-tts");
    let err = client
        .speech()
        .generate(SpeechRequest::new(model, "hello").timestamps(true))
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
}

#[test]
fn media_protocol_google_images_and_sizing_edge_cases() {
    use crate::media::protocol::{media_reference, modality_usage};

    let err = media_reference(&MediaAsset::from_url(""), None, "Test").unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidRequest { .. }));

    let usage = modality_usage(
        &[
            ("IMAGE".to_owned(), Some(u64::MAX)),
            ("image".to_owned(), Some(10)),
        ],
        &[],
    );
    assert_eq!(
        usage.image.and_then(|f| f.input).and_then(|m| m.tokens),
        Some(u64::MAX)
    );

    let model = google::Google::from_env()
        .api_key("test")
        .image("gemini-2.5-flash-image");
    let video = MediaAsset::from_url("HTTPS://example.com/clip.mp4").media_type("video/mp4");
    let req = ImageRequest::new(model, "describe").images([video]);
    let body = crate::protocols::google_images::GoogleImagesProtocol
        .encode_request(&req, MediaMode::Generate)
        .unwrap();
    let uri =
        body.json_object().unwrap()["contents"][0]["parts"][1]["fileData"]["fileUri"].as_str();
    assert_eq!(uri, Some("HTTPS://example.com/clip.mp4"));

    let zero = image_sizing::fit(
        Shape {
            aspect: Some("0:1"),
            resolution: None,
        },
        Limits::multiple(16),
    );
    assert_eq!(zero.width, 1024);
    assert_eq!(zero.height, 1024);
    let huge = image_sizing::fit(
        Shape {
            aspect: Some("1000000000000:1"),
            resolution: None,
        },
        Limits::multiple(16),
    );
    assert!(huge.width >= 16 && huge.height >= 16);
    let route = MediaIdentity::new("test", "Test", "test");
    let exact_err = image_sizing::exact(
        route,
        Shape {
            aspect: Some("0:1"),
            resolution: None,
        },
        Limits::multiple(16),
    )
    .unwrap_err();
    assert!(matches!(
        exact_err.reason(),
        AiErrorReason::Unsupported { .. }
    ));
}

#[tokio::test]
async fn media_caller_http_headers_override_auth_and_json_content_type() {
    use crate::HttpOptions;
    use crate::client::RunOptions;
    use crate::media::execute_media_http;
    use crate::media::multipart::MultipartForm;
    use crate::media::protocol::{
        call_followup, make_poll_context, resolve_exchange, submit_media_body,
    };

    // HttpOptions::merge replaces matching keys case-insensitively regardless of BTreeMap order.
    let base = HttpOptions::default().header("authorization", "Bearer model");
    let overlay = HttpOptions::default().header("Authorization", "Bearer req");
    let merged = base.merge(&overlay);
    assert_eq!(merged.headers.len(), 1);
    assert_eq!(
        merged.headers.get("Authorization").map(String::as_str),
        Some("Bearer req")
    );

    let transport =
        ScriptedTransport::new(|_, _| json_resp(200, serde_json::json!({ "ok": true })));
    let client = Client::builder()
        .transport(Arc::new(transport.clone()))
        .build()
        .unwrap();
    let model = crate::providers::openai::OpenAi::from_env()
        .api_key("sk-provider")
        .base_url("https://media.example.test/v1")
        .image("gpt-image-1");

    let caller_http = HttpOptions::default()
        .header("Authorization", "Bearer caller-media")
        .header("Content-Type", "application/vnd.test+json");

    // 1. execute_media_http (JSON + multipart)
    execute_media_http(
        client.executor().unwrap(),
        &model,
        "POST",
        "/audio/speech",
        Some(MediaBody::json(
            serde_json::json!({ "input": "hi" })
                .as_object()
                .unwrap()
                .clone(),
        )),
        &[],
        &caller_http,
        None,
        &RunOptions::default(),
    )
    .await
    .unwrap();

    let mut form = MultipartForm::new();
    form.add_text("model", "whisper-1");
    execute_media_http(
        client.executor().unwrap(),
        &model,
        "POST",
        "/audio/transcriptions",
        Some(MediaBody::multipart(form)),
        &[],
        &caller_http,
        None,
        &RunOptions::default(),
    )
    .await
    .unwrap();

    // 2. media::protocol (submit JSON, submit multipart, follow-up GET, PollContext::credentials)
    let exchange = resolve_exchange(
        &model,
        Some("https://media.example.test/v1".into()),
        Some(&caller_http),
        None,
        &RunOptions::default(),
    )
    .unwrap();
    submit_media_body(
        &client,
        &model,
        &exchange,
        "/images/generations",
        &MediaBody::json(
            serde_json::json!({ "prompt": "hi" })
                .as_object()
                .unwrap()
                .clone(),
        ),
    )
    .await
    .unwrap();

    let mut form2 = MultipartForm::new();
    form2.add_text("prompt", "edit");
    submit_media_body(
        &client,
        &model,
        &exchange,
        "/images/edits",
        &MediaBody::multipart(form2),
    )
    .await
    .unwrap();

    call_followup(&client, &model, &exchange, "GET", "/jobs/123")
        .await
        .unwrap();

    let poll = make_poll_context("123".into(), &model, &exchange, client.clock().clone());
    let creds = poll
        .credentials("https://media.example.test/v1/files/1")
        .await
        .unwrap();
    assert_eq!(
        creds.headers.get("authorization").map(String::as_str),
        Some("Bearer caller-media")
    );

    let calls = transport.calls();
    assert_eq!(calls.len(), 5);
    for call in &calls {
        assert_eq!(
            call.headers.get("authorization").map(String::as_str),
            Some("Bearer caller-media"),
            "url={}",
            call.url
        );
    }
    assert_eq!(
        calls[0].headers.get("content-type").map(String::as_str),
        Some("application/vnd.test+json")
    );
    assert!(
        calls[1]
            .headers
            .get("content-type")
            .unwrap()
            .starts_with("multipart/form-data; boundary=")
    );
    assert_eq!(
        calls[2].headers.get("content-type").map(String::as_str),
        Some("application/vnd.test+json")
    );
    assert!(
        calls[3]
            .headers
            .get("content-type")
            .unwrap()
            .starts_with("multipart/form-data; boundary=")
    );
}

#[cfg(feature = "alibaba")]
#[tokio::test]
async fn alibaba_video_submit_poll_cancel_and_status_mapping() {
    use crate::error::AiErrorReason;
    use crate::generation::GenerationStatus;
    use crate::media::video::VideoRequest;
    use crate::providers::alibaba::{Alibaba, AlibabaVideoOptions};
    use crate::schema::media::MediaAsset;
    use crate::schema::options::{AspectRatio, HttpOptions, Resolution};

    let seen = Arc::new(Mutex::new(Vec::<HttpRequest>::new()));
    let seen_clone = seen.clone();
    let client = Client::builder()
        .transport(Arc::new(CaptureTransport(move |req: HttpRequest| {
            let idx = {
                let mut guard = seen_clone.lock().unwrap();
                guard.push(req.clone());
                guard.len()
            };
            let body = if idx == 1 {
                serde_json::json!({
                    "output": { "task_id": "task-1", "task_status": "PENDING" },
                    "request_id": "submit-1"
                })
            } else if req.method == "POST" && req.url.ends_with("/cancel") {
                serde_json::json!("req-cancel-1")
            } else {
                serde_json::json!({
                    "output": {
                        "task_id": "task-1",
                        "task_status": "SUCCEEDED",
                        "video_url": "https://oss.example/video.mp4",
                        "output_format": "mp4",
                        "orig_prompt": "a white cat",
                        "actual_prompt": "a white cat on a sunny balcony"
                    },
                    "usage": {
                        "duration": 8,
                        "input_video_duration": 3,
                        "output_video_duration": 5,
                        "ratio": "16:9",
                        "SR": 720
                    },
                    "request_id": "poll-2"
                })
            };
            static_http_response(
                200,
                &[("content-type", "application/json")],
                Bytes::from(body.to_string()),
            )
        })))
        .build()
        .unwrap();

    let model = Alibaba::region("ap-southeast-1")
        .unwrap()
        .api_key("test")
        .video("happywan");

    let mut http = HttpOptions::default();
    http.headers.insert("x-request".into(), "yes".into());
    let req = VideoRequest::new(model.clone(), "a white cat sunning on a balcony")
        .start(MediaAsset::from_url("https://example.test/first.png"))
        .end(MediaAsset::from_url("https://example.test/last.png"))
        .references([
            MediaAsset::url_opt("https://example.test/style.png", Some("image/png"), None),
            MediaAsset::url_opt("https://example.test/clip.mp4", Some("video/mp4"), None),
            MediaAsset::url_opt("https://example.test/sound.wav", Some("audio/wav"), None),
        ])
        .aspect(AspectRatio::Auto)
        .resolution(Resolution::P720)
        .duration(Duration::from_secs(5))
        .sound(true)
        .native(
            AlibabaVideoOptions::new()
                .seed(7)
                .negative_prompt("blurry")
                .prompt_extend(true)
                .watermark(false)
                .reference_task_type("auto"),
        )
        .http(http);

    let response = client.video().generate(req).await.unwrap();
    client.video().cancel(&model, "task/1").await.unwrap();

    let calls = seen.lock().unwrap().clone();
    assert!(calls.len() >= 3);
    assert_eq!(calls[0].method, "POST");
    assert_eq!(
        calls[0].url,
        "https://dashscope-intl.aliyuncs.com/api/v1/services/aigc/video-generation/video-synthesis"
    );
    assert_eq!(
        calls[0]
            .headers
            .get("x-dashscope-async")
            .map(String::as_str),
        Some("enable")
    );
    assert_eq!(
        calls[0].headers.get("authorization").map(String::as_str),
        Some("Bearer test")
    );
    assert_eq!(
        calls[0].headers.get("x-request").map(String::as_str),
        Some("yes")
    );
    let sent_body: serde_json::Value =
        serde_json::from_slice(calls[0].body.as_deref().unwrap()).unwrap();
    assert_eq!(
        sent_body,
        serde_json::json!({
            "model": "happywan",
            "input": {
                "prompt": "a white cat sunning on a balcony",
                "negative_prompt": "blurry",
                "media": [
                    { "type": "first_frame", "url": "https://example.test/first.png" },
                    { "type": "last_frame", "url": "https://example.test/last.png" },
                    { "type": "reference_image", "url": "https://example.test/style.png" },
                    { "type": "reference_video", "url": "https://example.test/clip.mp4" },
                    { "type": "reference_audio", "url": "https://example.test/sound.wav" }
                ]
            },
            "parameters": {
                "resolution": "720P",
                "duration": 5,
                "audio": true,
                "seed": 7,
                "prompt_extend": true,
                "watermark": false,
                "reference_task_type": "auto"
            }
        })
    );

    // Neither poll GETs nor cancel POST may carry X-DashScope-Async.
    for call in &calls[1..] {
        assert!(
            !call
                .headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("x-dashscope-async")),
            "unexpected X-DashScope-Async on {} {}",
            call.method,
            call.url
        );
    }
    assert_eq!(calls[1].method, "GET");
    assert_eq!(
        calls[1].url,
        "https://dashscope-intl.aliyuncs.com/api/v1/tasks/task-1"
    );
    let cancel_call = calls.last().unwrap();
    assert_eq!(cancel_call.method, "POST");
    assert_eq!(
        cancel_call.url,
        "https://dashscope-intl.aliyuncs.com/api/v1/tasks/task%2F1/cancel"
    );

    assert_eq!(response.videos.len(), 1);
    assert_eq!(response.videos[0].media_type, "video/mp4");
    assert_eq!(
        response.videos[0]
            .info
            .as_ref()
            .and_then(|i| i.duration_seconds),
        Some(5.0)
    );
    assert!(response.videos[0].expires_at.is_some());
    let video_usage = response.usage.unwrap().video.unwrap();
    assert_eq!(video_usage.input.unwrap().seconds, Some(3.0));
    assert_eq!(video_usage.output.unwrap().seconds, Some(5.0));
    let meta = response.native.unwrap();
    let alibaba_meta = meta.get("alibaba").unwrap();
    assert_eq!(
        alibaba_meta.get("taskID").and_then(|v| v.as_str()),
        Some("task-1")
    );
    assert_eq!(
        alibaba_meta.get("requestID").and_then(|v| v.as_str()),
        Some("poll-2")
    );
    assert_eq!(
        alibaba_meta.get("ratio").and_then(|v| v.as_str()),
        Some("16:9")
    );
    assert_eq!(
        alibaba_meta.get("origPrompt").and_then(|v| v.as_str()),
        Some("a white cat")
    );
    assert_eq!(
        alibaba_meta.get("actualPrompt").and_then(|v| v.as_str()),
        Some("a white cat on a sunny balcony")
    );

    // Token Plan host-root base URL + 4K uppercasing.
    let tp_seen = Arc::new(Mutex::new(Vec::<HttpRequest>::new()));
    let tp_clone = tp_seen.clone();
    let tp_client = Client::builder()
        .transport(Arc::new(CaptureTransport(move |req: HttpRequest| {
            tp_clone.lock().unwrap().push(req);
            static_http_response(
                200,
                &[("content-type", "application/json")],
                Bytes::from_static(br#"{"output":{"task_id":"tp-1"}}"#),
            )
        })))
        .build()
        .unwrap();
    let tp_model = Alibaba::from_base_url("https://token-plan.maas.qwencloudapi.com")
        .api_key("test")
        .video("happyhorse-1.1-t2v");
    let job = tp_client
        .video()
        .start(VideoRequest::new(tp_model, "waves").resolution(Resolution::K4))
        .await
        .unwrap();
    assert_eq!(job.id, "tp-1");
    let tp_call = tp_seen.lock().unwrap()[0].clone();
    assert_eq!(
        tp_call.url,
        "https://token-plan.maas.qwencloudapi.com/api/v1/services/aigc/video-generation/video-synthesis"
    );
    let tp_body: serde_json::Value =
        serde_json::from_slice(tp_call.body.as_deref().unwrap()).unwrap();
    assert_eq!(tp_body["parameters"]["resolution"], "4K");

    // Status and failure classification.
    let status_of = |payload: serde_json::Value| {
        let model = model.clone();
        async move {
            let text = payload.to_string();
            let c = Client::builder()
                .transport(Arc::new(CaptureTransport(move |_| {
                    static_http_response(
                        200,
                        &[("content-type", "application/json")],
                        Bytes::from(text.clone()),
                    )
                })))
                .build()
                .unwrap();
            c.video().status(&model, "task-1").await.unwrap()
        }
    };
    assert!(matches!(
        status_of(serde_json::json!({ "output": { "task_status": "PENDING" } })).await,
        GenerationStatus::Running(_)
    ));
    assert!(matches!(
        status_of(serde_json::json!({ "output": { "task_status": "RUNNING" } })).await,
        GenerationStatus::Running(_)
    ));
    assert!(matches!(
        status_of(serde_json::json!({ "output": { "task_status": "CANCELED" } })).await,
        GenerationStatus::Cancelled
    ));
    assert!(matches!(
        status_of(serde_json::json!({ "output": { "task_status": "UNKNOWN" } })).await,
        GenerationStatus::Expired
    ));

    for (code, check) in [
        (
            "InvalidParameter.Duration",
            (|r: &AiErrorReason| matches!(r, AiErrorReason::InvalidRequest { .. }))
                as fn(&AiErrorReason) -> bool,
        ),
        ("InvalidApiKey", |r| {
            matches!(r, AiErrorReason::Authentication)
        }),
        ("Throttling.RateQuota", |r| {
            matches!(r, AiErrorReason::RateLimit { .. })
        }),
        ("DataInspectionFailed", |r| {
            matches!(r, AiErrorReason::ContentFilter)
        }),
        ("IPInfringementSuspect", |r| {
            matches!(r, AiErrorReason::ContentFilter)
        }),
        ("OutputVideoSensitiveContentDetected", |r| {
            matches!(r, AiErrorReason::ContentFilter)
        }),
        ("InternalError.Algo", |r| {
            matches!(r, AiErrorReason::Provider { .. })
        }),
    ] {
        let status = status_of(serde_json::json!({
            "output": { "task_status": "FAILED", "code": code, "message": "boom" }
        }))
        .await;
        match status {
            GenerationStatus::Failed { error } => {
                assert!(
                    check(error.reason()),
                    "unexpected reason for {code}: {:?}",
                    error.reason()
                );
            }
            other => panic!("expected failed for {code}, got {other:?}"),
        }
    }

    // Succeeded without video_url -> InvalidOutput.
    let no_url_client = Client::builder()
        .transport(Arc::new(CaptureTransport(|_| {
            static_http_response(
                200,
                &[("content-type", "application/json")],
                Bytes::from_static(br#"{"output":{"task_status":"SUCCEEDED"}}"#),
            )
        })))
        .build()
        .unwrap();
    let err = no_url_client
        .video()
        .result(&model, "task-1")
        .await
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::InvalidOutput { .. }));
}

#[cfg(feature = "alibaba")]
#[test]
fn alibaba_video_encodes_legacy_wan26_wan27_and_edit_wire_shapes() {
    use crate::error::AiErrorReason;
    use crate::media::protocol::VideoRouteProtocol;
    use crate::media::video::VideoRequest;
    use crate::protocols::alibaba_video::AlibabaVideoProtocol;
    use crate::providers::alibaba::Alibaba;
    use crate::schema::media::MediaAsset;
    use crate::schema::options::{AspectRatio, Resolution};

    let provider = Alibaba::region("ap-southeast-1").unwrap().api_key("test");
    let encode = |req: VideoRequest| {
        serde_json::Value::Object(
            AlibabaVideoProtocol
                .encode_start(&req)
                .unwrap()
                .json_object()
                .unwrap()
                .clone(),
        )
    };

    // wan2.6-i2v-flash: img_url + audio_url, resolution only (no ratio).
    assert_eq!(
        encode(
            VideoRequest::new(provider.video("wan2.6-i2v-flash"), "rap")
                .start(MediaAsset::from_url("https://example.test/first.png"))
                .reference(MediaAsset::url_opt(
                    "https://example.test/rap.mp3",
                    Some("audio/mpeg"),
                    None,
                ))
                .resolution(Resolution::P720)
                .aspect(AspectRatio::from("16:9"))
                .sound(true),
        ),
        serde_json::json!({
            "model": "wan2.6-i2v-flash",
            "input": {
                "prompt": "rap",
                "img_url": "https://example.test/first.png",
                "audio_url": "https://example.test/rap.mp3"
            },
            "parameters": { "resolution": "720P", "audio": true }
        })
    );

    // wan2.6-r2v: reference_urls + size from resolution & aspect.
    assert_eq!(
        encode(
            VideoRequest::new(provider.video("wan2.6-r2v"), "duet")
                .references([
                    MediaAsset::url_opt("https://example.test/a.mp4", Some("video/mp4"), None),
                    MediaAsset::url_opt("https://example.test/b.png", Some("image/png"), None),
                ])
                .resolution(Resolution::P720)
                .aspect(AspectRatio::from("9:16")),
        ),
        serde_json::json!({
            "model": "wan2.6-r2v",
            "input": {
                "prompt": "duet",
                "reference_urls": ["https://example.test/a.mp4", "https://example.test/b.png"]
            },
            "parameters": { "size": "720*1280" }
        })
    );

    // wan2.6-t2v: audio_url + default 1080P tier when only aspect is set, and explicit WxH normalization.
    assert_eq!(
        encode(
            VideoRequest::new(provider.video("wan2.6-t2v"), "fox")
                .reference(MediaAsset::url_opt(
                    "https://example.test/bg.mp3",
                    Some("audio/mpeg"),
                    None,
                ))
                .aspect(AspectRatio::from("1:1")),
        ),
        serde_json::json!({
            "model": "wan2.6-t2v",
            "input": { "prompt": "fox", "audio_url": "https://example.test/bg.mp3" },
            "parameters": { "size": "1440*1440" }
        })
    );
    assert_eq!(
        encode(
            VideoRequest::new(provider.video("wan2.6-t2v"), "fox")
                .resolution(Resolution::Other("1280x720".to_owned())),
        ),
        serde_json::json!({
            "model": "wan2.6-t2v",
            "input": { "prompt": "fox" },
            "parameters": { "size": "1280*720" }
        })
    );

    // Unsupported legacy size fails typed.
    let err = AlibabaVideoProtocol
        .encode_start(
            &VideoRequest::new(provider.video("wan2.6-t2v"), "fox")
                .resolution(Resolution::K4)
                .aspect(AspectRatio::from("16:9")),
        )
        .unwrap_err();
    assert!(matches!(err.reason(), AiErrorReason::Unsupported { .. }));

    // wan2.7-i2v: input.media with first_clip + driving_audio, no ratio.
    assert_eq!(
        encode(
            VideoRequest::new(provider.video("wan2.7-i2v"), "continue")
                .start(MediaAsset::from_url("https://example.test/first.png"))
                .references([
                    MediaAsset::url_opt("https://example.test/clip.mp4", Some("video/mp4"), None),
                    MediaAsset::url_opt("https://example.test/beat.wav", Some("audio/wav"), None),
                ])
                .resolution(Resolution::P1080)
                .aspect(AspectRatio::from("16:9")),
        ),
        serde_json::json!({
            "model": "wan2.7-i2v",
            "input": {
                "prompt": "continue",
                "media": [
                    { "type": "first_frame", "url": "https://example.test/first.png" },
                    { "type": "first_clip", "url": "https://example.test/clip.mp4" },
                    { "type": "driving_audio", "url": "https://example.test/beat.wav" }
                ]
            },
            "parameters": { "resolution": "1080P" }
        })
    );

    // wan2.7-t2v: audio_url + resolution & ratio.
    assert_eq!(
        encode(
            VideoRequest::new(provider.video("wan2.7-t2v"), "rain")
                .reference(MediaAsset::url_opt(
                    "https://example.test/rain.mp3",
                    Some("audio/mpeg"),
                    None,
                ))
                .resolution(Resolution::P720)
                .aspect(AspectRatio::from("16:9")),
        ),
        serde_json::json!({
            "model": "wan2.7-t2v",
            "input": { "prompt": "rain", "audio_url": "https://example.test/rain.mp3" },
            "parameters": { "resolution": "720P", "ratio": "16:9" }
        })
    );

    // Video-edit models: source video uses type "video"; happyhorse omits ratio, wan2.7-videoedit keeps it.
    assert_eq!(
        encode(
            VideoRequest::new(provider.video("happyhorse-1.0-video-edit"), "add sweater")
                .references([
                    MediaAsset::url_opt("https://example.test/src.mp4", Some("video/mp4"), None),
                    MediaAsset::url_opt(
                        "https://example.test/sweater.webp",
                        Some("image/webp"),
                        None,
                    ),
                ])
                .resolution(Resolution::P720)
                .aspect(AspectRatio::from("16:9")),
        ),
        serde_json::json!({
            "model": "happyhorse-1.0-video-edit",
            "input": {
                "prompt": "add sweater",
                "media": [
                    { "type": "video", "url": "https://example.test/src.mp4" },
                    { "type": "reference_image", "url": "https://example.test/sweater.webp" }
                ]
            },
            "parameters": { "resolution": "720P" }
        })
    );
    assert_eq!(
        encode(
            VideoRequest::new(provider.video("wan2.7-videoedit"), "restyle")
                .reference(MediaAsset::url_opt(
                    "https://example.test/src.mp4",
                    Some("video/mp4"),
                    None,
                ))
                .resolution(Resolution::P720)
                .aspect(AspectRatio::from("9:16")),
        ),
        serde_json::json!({
            "model": "wan2.7-videoedit",
            "input": {
                "prompt": "restyle",
                "media": [{ "type": "video", "url": "https://example.test/src.mp4" }]
            },
            "parameters": { "resolution": "720P", "ratio": "9:16" }
        })
    );

    // happyhorse-1.1-i2v: omits ratio.
    assert_eq!(
        encode(
            VideoRequest::new(provider.video("happyhorse-1.1-i2v"), "run")
                .start(MediaAsset::from_url("https://example.test/first.png"))
                .resolution(Resolution::P720)
                .aspect(AspectRatio::from("16:9")),
        ),
        serde_json::json!({
            "model": "happyhorse-1.1-i2v",
            "input": {
                "prompt": "run",
                "media": [{ "type": "first_frame", "url": "https://example.test/first.png" }]
            },
            "parameters": { "resolution": "720P" }
        })
    );
    // Non-media shapes (and wan2.7-r2v standalone audio) reject inputs they cannot carry instead of dropping them.
    let img = || MediaAsset::url_opt("https://example.test/a.png", Some("image/png"), None);
    let aud = || MediaAsset::url_opt("https://example.test/a.mp3", Some("audio/mpeg"), None);
    let untyped = || MediaAsset::from_url("https://example.test/blob");
    let rejected = [
        VideoRequest::new(provider.video("wan2.6-t2v"), "p").start(img()),
        VideoRequest::new(provider.video("wan2.6-t2v"), "p").end(img()),
        VideoRequest::new(provider.video("wan2.7-t2v"), "p").start(img()),
        VideoRequest::new(provider.video("wan2.7-t2v"), "p").reference(img()),
        VideoRequest::new(provider.video("wan2.7-t2v"), "p").reference(untyped()),
        VideoRequest::new(provider.video("wan2.7-t2v"), "p").references([aud(), aud()]),
        VideoRequest::new(provider.video("wan2.6-i2v"), "p")
            .start(img())
            .end(img()),
        VideoRequest::new(provider.video("wan2.6-i2v"), "p")
            .start(img())
            .reference(img()),
        VideoRequest::new(provider.video("wan2.6-i2v"), "p").reference(untyped()),
        VideoRequest::new(provider.video("wan2.6-i2v"), "p")
            .start(img())
            .references([aud(), aud()]),
        VideoRequest::new(provider.video("wan2.6-r2v"), "p")
            .start(img())
            .reference(img()),
        VideoRequest::new(provider.video("wan2.6-r2v"), "p")
            .end(img())
            .reference(img()),
        VideoRequest::new(provider.video("wan2.6-r2v"), "p").reference(aud()),
        VideoRequest::new(provider.video("wan2.7-r2v"), "p").references([img(), aud()]),
    ];
    for req in rejected {
        let model_id = req.model.id().as_str().to_owned();
        let err = AlibabaVideoProtocol
            .encode_start(&req)
            .expect_err(&format!("expected Unsupported for {model_id}"));
        assert!(
            matches!(err.reason(), AiErrorReason::Unsupported { .. }),
            "expected Unsupported for {model_id}, got {:?}",
            err.reason()
        );
    }
}
