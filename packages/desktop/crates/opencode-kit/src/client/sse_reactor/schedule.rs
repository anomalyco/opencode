//! Task-pool dial scheduling, `spawn_after` reconnect timers, and `wake_reconnects()` epoch
//! coordination for native SSE streams.

use std::collections::HashMap;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use rune_core::Waker;
use rune_core::time::Instant;

use super::attach_to_reactor;
use crate::client::sse::dial_sse;
use crate::client::worker::{StreamEffect, StreamEvent, StreamState, stream_step};
use crate::client::{Incoming, Server, http, streams};
use crate::wire_error::WireError;

struct WaitingRetry {
    stream: Arc<streams::Stream>,
    epoch: u64,
    state: StreamState,
}

struct Waiters {
    wake_epoch: u64,
    next_token: u64,
    pending: HashMap<u64, WaitingRetry>,
}

static WAITERS: OnceLock<Mutex<Waiters>> = OnceLock::new();

fn lock_waiters() -> MutexGuard<'static, Waiters> {
    WAITERS
        .get_or_init(|| Mutex::new(Waiters { wake_epoch: 0, next_token: 1, pending: HashMap::new() }))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn current_wake_epoch() -> u64 {
    lock_waiters().wake_epoch
}

/// Starts a tracked native `/api/event` stream on Rune's shared task pool and shared poller.
pub(in crate::client) fn start_events(
    server: &Server,
    idle: Duration,
    inbox_tx: &Sender<Incoming>,
    wake: &Waker,
) -> io::Result<Arc<streams::Stream>> {
    let (stream, epoch) = streams::Stream::new(server.clone(), idle, inbox_tx.clone(), wake.clone());
    if let Err(err) = spawn_dial(Arc::clone(&stream), epoch, StreamState::Initial) {
        stream.close();
        return Err(err);
    }
    Ok(stream)
}

/// Starts a specific `streams::Stream` epoch (used by `streams::verify` when replacing a stale stream).
pub(in crate::client) fn start_epoch(stream: Arc<streams::Stream>, epoch: u64, resumed: bool) {
    let state = if resumed { StreamState::Reconnecting { attempt: 1, last_error: None } } else { StreamState::Initial };
    if spawn_dial(Arc::clone(&stream), epoch, state.clone()).is_err() {
        park_retry(stream, epoch, state);
    }
}

/// Interrupts all sleeping SSE reconnect timers immediately via monotonic `wake_epoch`, leaving
/// healthy open streams untouched.
pub(in crate::client) fn wake_reconnects() {
    let woken: Vec<WaitingRetry> = {
        let mut waiters = lock_waiters();
        waiters.wake_epoch = waiters.wake_epoch.wrapping_add(1);
        let list = waiters.pending.drain().map(|(_, entry)| entry).collect();
        if waiters.pending.capacity() > 32 { waiters.pending.shrink_to(16); }
        list
    };
    for mut entry in woken {
        if !entry.stream.live(entry.epoch) { continue; }
        stream_step(&mut entry.state, StreamEvent::WaitElapsed);
        if spawn_dial(Arc::clone(&entry.stream), entry.epoch, entry.state.clone()).is_err() {
            park_retry(entry.stream, entry.epoch, entry.state);
        }
    }
}

/// Prunes retry timers for closed or superseded epochs.
pub(super) fn prune_waiters() {
    let mut waiters = lock_waiters();
    waiters.pending.retain(|_, entry| entry.stream.live(entry.epoch));
    if waiters.pending.capacity() > 32 && waiters.pending.len() <= 8 {
        waiters.pending.shrink_to(16);
    }
}

/// Parks a retry in `WAITERS` without permanently closing the stream when a transient task-pool
/// spawn fails, so the next `wake_reconnects()` or `streams::verify()` can recover it cleanly.
fn park_retry(stream: Arc<streams::Stream>, epoch: u64, state: StreamState) {
    let mut waiters = lock_waiters();
    if !stream.live(epoch) { return; }
    let token = waiters.next_token;
    waiters.next_token = waiters.next_token.wrapping_add(1);
    waiters.pending.insert(token, WaitingRetry { stream, epoch, state });
}

fn spawn_dial(stream: Arc<streams::Stream>, epoch: u64, state: StreamState) -> io::Result<()> {
    if !stream.live(epoch) { return Ok(()); }
    rune_core::task::spawn("opencode-sse-dial", move || dial_once(stream, epoch, state))
}

fn dial_once(stream: Arc<streams::Stream>, epoch: u64, state: StreamState) {
    if !stream.live(epoch) { return; }
    let dial_wake_epoch = current_wake_epoch();
    match dial_sse(&stream.server) {
        Ok(connected) => {
            if !stream.live(epoch) { drop(connected); return; }
            attach_to_reactor(connected, stream, epoch, state, dial_wake_epoch);
        }
        Err(err) => {
            if !stream.live(epoch) { return; }
            handle_failure(stream, epoch, state, err, dial_wake_epoch);
        }
    }
}

pub(super) struct FailedStream {
    pub stream: Arc<streams::Stream>,
    pub epoch: u64,
    pub state: StreamState,
    pub error: WireError,
    pub dial_wake_epoch: u64,
}

/// Reports and reschedules a batch of failed streams, isolating each stream's `Waker` callback so
/// one panicking subscriber cannot abort teardown of sibling connections.
pub(super) fn notify_failures_isolated(failures: Vec<FailedStream>) {
    for item in failures {
        catch_unwind(AssertUnwindSafe(move || {
            handle_failure(item.stream, item.epoch, item.state, item.error, item.dial_wake_epoch);
        }))
        .ok();
    }
}

pub(super) fn handle_failure(
    stream: Arc<streams::Stream>,
    epoch: u64,
    mut state: StreamState,
    error: WireError,
    dial_wake_epoch: u64,
) {
    if !stream.live(epoch) {
        stream_step(&mut state, StreamEvent::Closed);
        return;
    }
    let loopback = http::loopback(&stream.server.base);
    let mut wait_ms: Option<u64> = None;
    for effect in stream_step(&mut state, StreamEvent::Failed { error, loopback, now: Instant::now() }) {
        match effect {
            StreamEffect::ReportDown { error, wake: _ } => {
                // Sent and woken on every retry: `EventHub` drains `inbox` inside `wake`, so
                // skipping `wake` on identical retries would buffer `StreamDown` while offline.
                if stream.inbox.send(Incoming::StreamDown(error)).is_err() {
                    stream.close();
                    stream_step(&mut state, StreamEvent::Closed);
                    return;
                }
                (stream.wake)();
            }
            StreamEffect::Wait { delay_ms } => wait_ms = Some(delay_ms),
            StreamEffect::DeliverHandshake(_) | StreamEffect::DeliverFrame | StreamEffect::RejectHandshake(_) => {}
        }
    }
    if let Some(delay_ms) = wait_ms {
        schedule_wait(stream, epoch, state, delay_ms, dial_wake_epoch);
    }
}

enum WaitSlot {
    Closed,
    WakeNow(StreamState),
    Scheduled(u64),
}

fn schedule_wait(
    stream: Arc<streams::Stream>,
    epoch: u64,
    state: StreamState,
    delay_ms: u64,
    dial_wake_epoch: u64,
) {
    let slot = {
        let mut waiters = lock_waiters();
        if !stream.live(epoch) {
            WaitSlot::Closed
        } else if waiters.wake_epoch != dial_wake_epoch {
            WaitSlot::WakeNow(state)
        } else {
            let token = waiters.next_token;
            waiters.next_token = waiters.next_token.wrapping_add(1);
            waiters.pending.insert(token, WaitingRetry { stream: Arc::clone(&stream), epoch, state });
            WaitSlot::Scheduled(token)
        }
    };

    match slot {
        WaitSlot::Closed => {}
        WaitSlot::WakeNow(mut state) => {
            stream_step(&mut state, StreamEvent::WaitElapsed);
            if spawn_dial(Arc::clone(&stream), epoch, state.clone()).is_err() {
                park_retry(stream, epoch, state);
            }
        }
        WaitSlot::Scheduled(token) => {
            // If `spawn_after` fails transiently, keep the entry parked in `WAITERS` rather than
            // permanently closing the stream so `wake_reconnects()` / `streams::verify()` can recover.
            rune_core::task::spawn_after("opencode-sse-dial", Duration::from_millis(delay_ms), move || {
                fire_wait_token(token);
            })
            .ok();
        }
    }
}

fn fire_wait_token(token: u64) {
    let entry = {
        let mut waiters = lock_waiters();
        let entry = waiters.pending.remove(&token);
        if waiters.pending.capacity() > 32 && waiters.pending.len() <= 8 {
            waiters.pending.shrink_to(16);
        }
        entry
    };
    let Some(mut entry) = entry else { return };
    if !entry.stream.live(entry.epoch) { return; }
    stream_step(&mut entry.state, StreamEvent::WaitElapsed);
    dial_once(entry.stream, entry.epoch, entry.state);
}
