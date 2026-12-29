//! Explicit per-connection FIFO outbound queue for `experimental.browser` v4 (`state` and
//! `result` HTTP POSTs), backed by Rune's shared task pool (`rune::task::spawn` /
//! `rune::task::spawn_after`) so idle attachments hold zero `browser-rpc-out` OS threads and
//! transient state-publish retries never sleep on a worker thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use opencode_kit::browser_rpc::{BrowserState, LocationRef, Outcome, RpcCallErrorKind, failure_code};
use opencode_kit::client::Server;
use rune::Waker;

/// Monotonic counter bumped whenever any `OutboundWorker` drains its last queued/in-flight
/// `OutboundMsg::Result` to zero, allowing `ReconcileStamp` to re-run without per-frame polling.
static OUTBOUND_RESULTS_VER: AtomicU64 = AtomicU64::new(0);

pub(in super::super) fn outbound_results_version() -> u64 {
    OUTBOUND_RESULTS_VER.load(Ordering::Acquire)
}

const STATE_RETRY_MIN_MS: u64 = 250;
const STATE_RETRY_MAX_MS: u64 = 10_000;
const MAX_OUTBOUND_QUEUE: usize = 128;
const MAX_CANCELLED_IDS: usize = 256;

/// Messages sent from the UI thread to one attachment's ordered FIFO HTTP queue.
pub(in super::super) enum OutboundMsg {
    State(BrowserState),
    Result { request_id: String, outcome: Outcome },
}

/// Replaced or cleared payloads returned by [`QueueInner::step`] so potentially large
/// `BrowserState` / `Outcome` buffers are dropped outside the queue mutex.
enum Dropped {
    None,
    One(OutboundMsg),
    Many(VecDeque<OutboundMsg>),
}

impl Dropped {
    fn push(&mut self, msg: OutboundMsg) {
        let prev = std::mem::replace(self, Self::None);
        *self = match prev {
            Self::None => Self::One(msg),
            Self::One(first) => {
                let mut list = VecDeque::with_capacity(2);
                list.push_back(first);
                list.push_back(msg);
                Self::Many(list)
            }
            Self::Many(mut list) => {
                list.push_back(msg);
                Self::Many(list)
            }
        };
    }

    fn extend_deque(&mut self, mut items: VecDeque<OutboundMsg>) {
        if items.is_empty() {
            return;
        }
        let prev = std::mem::replace(self, Self::None);
        *self = match prev {
            Self::None => Self::Many(items),
            Self::One(first) => {
                items.push_front(first);
                Self::Many(items)
            }
            Self::Many(mut list) => {
                list.append(&mut items);
                Self::Many(list)
            }
        };
    }
}

/// Explicit lifecycle state of one connection's serial outbound drain (single source of truth,
/// including `Stopped`).
enum DrainState {
    /// No task running or scheduled; holds zero OS threads while idle.
    Idle,
    /// One shared task-pool worker owns the serial drain loop.
    Draining,
    /// A transient `browser_rpc_state` error is waiting on `rune::task::spawn_after` before
    /// retrying `state` (zero worker threads parked during backoff).
    RetryScheduled { state: BrowserState, delay_ms: u64 },
    /// Connection ended, disposed, or stopped after an unexpected unwind; queued work discarded
    /// and future sends ignored until `ensure_outbound` creates a fresh worker.
    Stopped,
}

enum DrainEvent {
    Enqueue(OutboundMsg),
    NextItem,
    StateRetry { state: BrowserState, failed_delay_ms: Option<u64> },
    RetryDue,
    SpawnFailed,
    Stop,
}

enum DrainEffect {
    None,
    SpawnDrain,
    ScheduleRetry(Duration),
    RunItem { msg: OutboundMsg, retry_delay_ms: Option<u64> },
}

struct QueueInner {
    state: DrainState,
    pending: VecDeque<OutboundMsg>,
    cancelled: VecDeque<String>,
    in_flight_result: bool,
}

impl QueueInner {
    /// Queued results actively being drained/retry-scheduled plus any currently in-flight result.
    /// Excludes orphaned items in `Idle` (after `SpawnFailed`) or `Stopped` so disposal never wedges.
    fn active_results(&self) -> usize {
        let in_flight = usize::from(self.in_flight_result);
        if matches!(self.state, DrainState::Stopped | DrainState::Idle) {
            return in_flight;
        }
        let queued = self
            .pending
            .iter()
            .filter(|m| matches!(m, OutboundMsg::Result { .. }))
            .count();
        queued + in_flight
    }

    fn coalesce_front_state(&mut self, mut state: BrowserState, dropped: &mut Dropped) -> BrowserState {
        while matches!(self.pending.front(), Some(OutboundMsg::State(_))) {
            if let Some(OutboundMsg::State(newer)) = self.pending.pop_front() {
                let old = std::mem::replace(&mut state, newer);
                dropped.push(OutboundMsg::State(old));
            }
        }
        state
    }

    fn push_bounded(&mut self, msg: OutboundMsg, dropped: &mut Dropped) {
        if let OutboundMsg::State(newer) = msg {
            if let Some(OutboundMsg::State(slot)) = self.pending.back_mut() {
                let old = std::mem::replace(slot, newer);
                dropped.push(OutboundMsg::State(old));
                return;
            }
            if self.pending.len() < MAX_OUTBOUND_QUEUE {
                self.pending.push_back(OutboundMsg::State(newer));
            } else {
                dropped.push(OutboundMsg::State(newer));
            }
            return;
        }
        if self.pending.len() < MAX_OUTBOUND_QUEUE {
            self.pending.push_back(msg);
        } else {
            dropped.push(msg);
        }
    }

    fn prepend_state_bounded(&mut self, state: BrowserState, dropped: &mut Dropped) {
        // If a newer `State` is already at the front of `pending`, keep it and drop the older one.
        if matches!(self.pending.front(), Some(OutboundMsg::State(_))) {
            dropped.push(OutboundMsg::State(state));
            return;
        }
        if self.pending.len() < MAX_OUTBOUND_QUEUE {
            self.pending.push_front(OutboundMsg::State(state));
        } else {
            dropped.push(OutboundMsg::State(state));
        }
    }

    fn step(&mut self, event: DrainEvent) -> (DrainEffect, Dropped) {
        let mut dropped = Dropped::None;
        let effect = match event {
            DrainEvent::Enqueue(msg) => {
                if matches!(self.state, DrainState::Stopped) {
                    dropped.push(msg);
                    return (DrainEffect::None, dropped);
                }
                let msg = match (&mut self.state, msg) {
                    (DrainState::RetryScheduled { state: retrying, .. }, OutboundMsg::State(newer))
                        if self.pending.is_empty() =>
                    {
                        let old = std::mem::replace(retrying, newer);
                        dropped.push(OutboundMsg::State(old));
                        return (DrainEffect::None, dropped);
                    }
                    (_, msg) => msg,
                };
                self.push_bounded(msg, &mut dropped);
                if matches!(self.state, DrainState::Idle) {
                    self.state = DrainState::Draining;
                    DrainEffect::SpawnDrain
                } else {
                    DrainEffect::None
                }
            }
            DrainEvent::NextItem => {
                if !matches!(self.state, DrainState::Draining) {
                    return (DrainEffect::None, dropped);
                }
                match self.pending.pop_front() {
                    None => {
                        self.state = DrainState::Idle;
                        DrainEffect::None
                    }
                    Some(OutboundMsg::State(state)) => {
                        let latest = self.coalesce_front_state(state, &mut dropped);
                        DrainEffect::RunItem {
                            msg: OutboundMsg::State(latest),
                            retry_delay_ms: None,
                        }
                    }
                    Some(res @ OutboundMsg::Result { .. }) => {
                        self.in_flight_result = true;
                        DrainEffect::RunItem { msg: res, retry_delay_ms: None }
                    }
                }
            }
            DrainEvent::StateRetry { state, failed_delay_ms } => {
                if !matches!(self.state, DrainState::Draining) {
                    dropped.push(OutboundMsg::State(state));
                    return (DrainEffect::None, dropped);
                }
                let latest = self.coalesce_front_state(state, &mut dropped);
                let wait_ms = failed_delay_ms
                    .map_or(STATE_RETRY_MIN_MS, |prev| prev.saturating_mul(2).min(STATE_RETRY_MAX_MS));
                self.state = DrainState::RetryScheduled { state: latest, delay_ms: wait_ms };
                DrainEffect::ScheduleRetry(Duration::from_millis(wait_ms))
            }
            DrainEvent::RetryDue => {
                let prev = std::mem::replace(&mut self.state, DrainState::Idle);
                match prev {
                    DrainState::RetryScheduled { state, delay_ms } => {
                        let latest = self.coalesce_front_state(state, &mut dropped);
                        self.state = DrainState::Draining;
                        DrainEffect::RunItem {
                            msg: OutboundMsg::State(latest),
                            retry_delay_ms: Some(delay_ms),
                        }
                    }
                    other => {
                        self.state = other;
                        DrainEffect::None
                    }
                }
            }
            DrainEvent::SpawnFailed => {
                let prev = std::mem::replace(&mut self.state, DrainState::Idle);
                match prev {
                    DrainState::Draining => {}
                    DrainState::RetryScheduled { state, .. } => {
                        self.prepend_state_bounded(state, &mut dropped);
                    }
                    other => {
                        self.state = other;
                    }
                }
                DrainEffect::None
            }
            DrainEvent::Stop => {
                let prev = std::mem::replace(&mut self.state, DrainState::Stopped);
                if let DrainState::RetryScheduled { state, .. } = prev {
                    dropped.push(OutboundMsg::State(state));
                }
                dropped.extend_deque(std::mem::take(&mut self.pending));
                DrainEffect::None
            }
        };
        (effect, dropped)
    }
}

struct Shared {
    server: Server,
    location: LocationRef,
    session_id: String,
    connection_id: String,
    waker: Option<Waker>,
    pending_results: AtomicUsize,
    inner: Mutex<QueueInner>,
}

impl Shared {
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, QueueInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sync_pending_results(&self, count: usize) -> bool {
        let prev = self.pending_results.swap(count, Ordering::AcqRel);
        if prev > 0 && count == 0 {
            OUTBOUND_RESULTS_VER.fetch_add(1, Ordering::Release);
            return true;
        }
        false
    }

    fn notify_if_drained(&self, drained: bool) {
        if drained
            && let Some(w) = &self.waker
        {
            w();
        }
    }

    fn step(&self, event: DrainEvent) -> DrainEffect {
        let (effect, dropped, drained) = {
            let mut inner = self.lock_inner();
            let (effect, dropped) = inner.step(event);
            let drained = self.sync_pending_results(inner.active_results());
            (effect, dropped, drained)
        };
        drop(dropped);
        self.notify_if_drained(drained);
        effect
    }

    fn is_stopped(&self) -> bool {
        matches!(self.lock_inner().state, DrainState::Stopped)
    }

    fn should_skip_result(&self, req_id: &str) -> bool {
        let inner = self.lock_inner();
        matches!(inner.state, DrainState::Stopped)
            || inner.cancelled.iter().any(|r| r == req_id)
    }
}

/// Disarms on normal loop exit; stops the queue if a task unwinds unexpectedly so `Draining`
/// or `RetryScheduled` can never remain wedged.
struct PanicStop<'a> {
    shared: &'a Shared,
    armed: bool,
}

impl Drop for PanicStop<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.shared.step(DrainEvent::Stop);
        }
    }
}

/// Ordered, bounded FIFO outbound HTTP dispatcher scoped to one `connection_id`.
pub(in super::super) struct OutboundWorker {
    connection_id: String,
    shared: Arc<Shared>,
}

impl OutboundWorker {
    pub(super) fn new(
        server: Server,
        location: LocationRef,
        session_id: String,
        connection_id: String,
        waker: Option<Waker>,
    ) -> Self {
        let shared = Arc::new(Shared {
            server,
            location,
            session_id,
            connection_id: connection_id.clone(),
            waker,
            pending_results: AtomicUsize::new(0),
            inner: Mutex::new(QueueInner {
                state: DrainState::Idle,
                pending: VecDeque::new(),
                cancelled: VecDeque::new(),
                in_flight_result: false,
            }),
        });
        Self { connection_id, shared }
    }

    pub(super) fn connection_id(&self) -> &str {
        &self.connection_id
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.shared.is_stopped()
    }

    pub(super) fn has_pending_results(&self) -> bool {
        self.shared.pending_results.load(Ordering::Acquire) > 0
    }

    pub(super) fn enqueue(&self, msg: OutboundMsg) {
        if matches!(self.shared.step(DrainEvent::Enqueue(msg)), DrainEffect::SpawnDrain) {
            spawn_drain(Arc::clone(&self.shared));
        }
    }

    /// FIFO-evicting cancellation tracker so a 256th cancel never clears the 255th entry.
    pub(super) fn mark_cancelled(&self, request_id: &str) {
        let evicted = {
            let mut inner = self.shared.lock_inner();
            if inner.cancelled.iter().any(|r| r == request_id) {
                None
            } else {
                let old = (inner.cancelled.len() >= MAX_CANCELLED_IDS)
                    .then(|| inner.cancelled.pop_front())
                    .flatten();
                inner.cancelled.push_back(request_id.to_owned());
                old
            }
        };
        drop(evicted);
    }

    pub(super) fn stop(&self) {
        let _ = self.shared.step(DrainEvent::Stop);
    }
}

impl Drop for OutboundWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn_drain(shared: Arc<Shared>) {
    let task_shared = Arc::clone(&shared);
    if rune::task::spawn("browser-rpc-out", move || run_drain(task_shared, None)).is_err() {
        let _ = shared.step(DrainEvent::SpawnFailed);
    }
}

fn schedule_retry(shared: Arc<Shared>, delay: Duration) {
    let task_shared = Arc::clone(&shared);
    if rune::task::spawn_after("browser-rpc-out", delay, move || {
        if let DrainEffect::RunItem { msg, retry_delay_ms } = task_shared.step(DrainEvent::RetryDue) {
            run_drain(task_shared, Some((msg, retry_delay_ms)));
        }
    })
    .is_err()
    {
        let _ = shared.step(DrainEvent::SpawnFailed);
    }
}

fn run_drain(shared: Arc<Shared>, mut first: Option<(OutboundMsg, Option<u64>)>) {
    let mut guard = PanicStop { shared: &shared, armed: true };
    loop {
        let (msg, retry_delay_ms) = match first.take() {
            Some(pair) => {
                if shared.is_stopped() {
                    drop(pair);
                    guard.armed = false;
                    return;
                }
                pair
            }
            None => match shared.step(DrainEvent::NextItem) {
                DrainEffect::RunItem { msg, retry_delay_ms } => (msg, retry_delay_ms),
                DrainEffect::None | DrainEffect::SpawnDrain | DrainEffect::ScheduleRetry(_) => {
                    guard.armed = false;
                    return;
                }
            },
        };
        match msg {
            OutboundMsg::State(state) => {
                match shared.server.browser_rpc_state(
                    &shared.location,
                    &shared.session_id,
                    &shared.connection_id,
                    &state,
                ) {
                    Ok(()) => {}
                    Err(err)
                        if matches!(
                            err.kind(),
                            RpcCallErrorKind::Unavailable(_)
                                | RpcCallErrorKind::Unsupported(_)
                                | RpcCallErrorKind::InvalidInput(_)
                                | RpcCallErrorKind::Aborted
                        ) => {}
                    Err(_) => {
                        let eff = shared.step(DrainEvent::StateRetry {
                            state,
                            failed_delay_ms: retry_delay_ms,
                        });
                        if let DrainEffect::ScheduleRetry(delay) = eff {
                            schedule_retry(Arc::clone(&shared), delay);
                        }
                        guard.armed = false;
                        return;
                    }
                }
            }
            OutboundMsg::Result { request_id, outcome } => {
                struct FinishResult<'a>(&'a Shared);
                impl Drop for FinishResult<'_> {
                    fn drop(&mut self) {
                        let drained = {
                            let mut inner = self.0.lock_inner();
                            inner.in_flight_result = false;
                            self.0.sync_pending_results(inner.active_results())
                        };
                        self.0.notify_if_drained(drained);
                    }
                }
                let _finish = FinishResult(&shared);
                if !shared.should_skip_result(&request_id) {
                    send_result(&shared, &request_id, &outcome);
                }
            }
        }
    }
}

fn send_result(shared: &Shared, request_id: &str, outcome: &Outcome) {
    let outcome = match shared.server.browser_rpc_result(
        &shared.location,
        &shared.session_id,
        &shared.connection_id,
        request_id,
        outcome,
    ) {
        Ok(()) => return,
        Err(err) => match err.into_kind() {
            RpcCallErrorKind::InvalidInput(msg) => Outcome::fail(failure_code::OPERATION_FAILED, msg),
            _ => return,
        },
    };
    if shared.should_skip_result(request_id) {
        return;
    }
    drop(shared.server.browser_rpc_result(
        &shared.location,
        &shared.session_id,
        &shared.connection_id,
        request_id,
        &outcome,
    ));
}
