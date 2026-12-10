//! Native shared SSE reactor (`opencode-events-rune`): short-lived `2 s` HTTP/TLS `/api/event`
//! dials and reconnect timers run on Rune's shared task pool (`rune_core::task::{spawn,
//! spawn_after}`), while all open non-blocking SSE sockets multiplex onto ONE lazily-started
//! `1 MiB`-stack `polling::Poller` thread that exits cleanly when zero streams remain.

mod schedule;

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use rune_core::time::Instant;

use self::schedule::{FailedStream, current_wake_epoch, handle_failure, notify_failures_isolated, prune_waiters};
pub(super) use self::schedule::{start_epoch, start_events, wake_reconnects};
use super::polled::{PolledSocket, PolledSseStream};
use super::sse::{ChunkState, ChunkStep, ConnectedSse, FrameAccumulator, FrameOutcome, SseLineBuffer, down};
use super::streams;
use super::worker::{FrameDelivery, StreamEvent, StreamState, deliver_frame_effects, stream_step};
use crate::wire_error::{WireError, WireKind, read_failure};

/// Stack size for the single shared `opencode-events-rune` poller thread (`1 MiB`).
const REACTOR_STACK_BYTES: usize = 1024 * 1024;
/// Scratch read buffer size (`16 KiB`, matching one full TLS 1.2/1.3 plaintext record).
const READ_BUF_BYTES: usize = 16 * 1024;
/// Maximum `read()` calls per socket per reactor turn before yielding to sibling sockets.
const MAX_READS_PER_TURN: usize = 32;
/// Idle grace period before the shared `opencode-events-rune` thread drains its thread-local heap.
const IDLE_COLLECT_DELAY: Duration = Duration::from_secs(2);
/// Minimum interval between consecutive `rune_core::task::idle()` runs on `opencode-events-rune`.
const IDLE_COLLECT_MIN_GAP: Duration = Duration::from_secs(30);
/// Floor below which a remaining wait clamps up to `1 ms` so millisecond OS waits never busy-spin.
const MIN_WAIT_SLICE: Duration = Duration::from_millis(1);

/// Explicit idle-heap collection state machine for `opencode-events-rune`
/// (`2 s` quiet grace, `30 s` minimum cooldown, zero extra wakeups once `Clean`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SseIdle {
    Clean { last: Option<Instant> },
    Dirty { last: Option<Instant> },
    Cooling { last: Option<Instant>, deadline: Instant },
}

enum SseIdleEvent { Worked, Quiet { now: Instant } }
enum SseIdleStep { Wait(Duration), Collect, Park }

fn step_sse_idle(state: &mut SseIdle, event: SseIdleEvent) -> SseIdleStep {
    match (*state, event) {
        (SseIdle::Clean { last } | SseIdle::Dirty { last } | SseIdle::Cooling { last, .. }, SseIdleEvent::Worked) => {
            *state = SseIdle::Dirty { last };
            SseIdleStep::Park
        }
        (SseIdle::Dirty { last }, SseIdleEvent::Quiet { now }) => {
            let quiet = now + IDLE_COLLECT_DELAY;
            let deadline = last.map_or(quiet, |prev| (prev + IDLE_COLLECT_MIN_GAP).max(quiet));
            *state = SseIdle::Cooling { last, deadline };
            SseIdleStep::Wait(deadline.saturating_duration_since(now))
        }
        (SseIdle::Cooling { deadline, .. }, SseIdleEvent::Quiet { now }) => match deadline.checked_duration_since(now) {
            Some(rem) if rem >= MIN_WAIT_SLICE => SseIdleStep::Wait(rem),
            _ => {
                *state = SseIdle::Clean { last: Some(now) };
                SseIdleStep::Collect
            }
        },
        (SseIdle::Clean { .. }, SseIdleEvent::Quiet { .. }) => SseIdleStep::Park,
    }
}

/// Explicit per-socket SSE deadline phase (`packages/client/src/solid/connection.ts:32,81-109`):
/// `AwaitingConnected` clamps the total handshake window to `CONNECT_TIMEOUT` (2 s) even if
/// comments or heartbeats arrive; `Open` resets the idle deadline (`EVENTS_IDLE`, 45 s) on any
/// received decoded body bytes (`packages/client/src/solid/connection.ts:84-91`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SseSocketState {
    AwaitingConnected { deadline: Instant },
    Open { last_heard: Instant, idle_limit: Duration },
}

enum SseSocketEvent {
    BytesHeard { now: Instant },
    Connected { now: Instant, idle_limit: Duration },
    Tick { now: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SseSocketEffect { Continue, TimedOut }

impl SseSocketState {
    fn deadline(self) -> Instant {
        match self {
            Self::AwaitingConnected { deadline } => deadline,
            Self::Open { last_heard, idle_limit } => last_heard + idle_limit,
        }
    }

    fn step(&mut self, event: SseSocketEvent) -> SseSocketEffect {
        match (*self, event) {
            (Self::AwaitingConnected { deadline }, SseSocketEvent::BytesHeard { now }) => {
                if now >= deadline { SseSocketEffect::TimedOut } else { SseSocketEffect::Continue }
            }
            (Self::Open { idle_limit, .. }, SseSocketEvent::BytesHeard { now }) => {
                *self = Self::Open { last_heard: now, idle_limit };
                SseSocketEffect::Continue
            }
            (Self::AwaitingConnected { .. } | Self::Open { .. }, SseSocketEvent::Connected { now, idle_limit }) => {
                *self = Self::Open { last_heard: now, idle_limit };
                SseSocketEffect::Continue
            }
            (state, SseSocketEvent::Tick { now }) => {
                if now >= state.deadline() { SseSocketEffect::TimedOut } else { SseSocketEffect::Continue }
            }
        }
    }
}

/// Whether the underlying TLS stream has encrypted records waiting to flush (`rustls::wants_write`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TlsWriteState { Idle, WantWrite }

/// Explicit per-socket OS poller arming state (`polling` uses oneshot interest by default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArmedInterest { Disarmed, Readable, ReadWrite }

/// Explicit per-turn read progress budget so one busy stream never starves sibling sockets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadBudget { Drained, Continue }

enum SseExit { Closed, Failed(WireError) }

struct PendingAttach {
    connected: ConnectedSse,
    stream: Arc<streams::Stream>,
    epoch: u64,
    stream_state: StreamState,
    dial_wake_epoch: u64,
}

struct ActiveSse {
    sock: PolledSseStream,
    stream: Arc<streams::Stream>,
    epoch: u64,
    stream_state: StreamState,
    socket_state: SseSocketState,
    dial_wake_epoch: u64,
    leftover: Vec<u8>,
    chunk_state: ChunkState,
    line_buf: SseLineBuffer,
    accumulator: FrameAccumulator,
    tls_write: TlsWriteState,
    armed: ArmedInterest,
    read_budget: ReadBudget,
}

/// Explicit lifecycle state of the single process-wide `opencode-events-rune` reactor thread.
///
/// Strict lock order: `REACTOR` -> `Stream::track`, and `WAITERS` -> `Stream::track`.
/// `REACTOR` and `WAITERS` are never nested, and `Waker` callbacks always run with no locks held.
enum ReactorState {
    Stopped,
    Running { poller: Arc<polling::Poller>, incoming: VecDeque<PendingAttach> },
}

static REACTOR: OnceLock<Mutex<ReactorState>> = OnceLock::new();

fn lock_reactor() -> MutexGuard<'static, ReactorState> {
    REACTOR.get_or_init(|| Mutex::new(ReactorState::Stopped)).lock().unwrap_or_else(PoisonError::into_inner)
}

/// Unwind-safe guard for `opencode-events-rune`: if `poller.wait` fails or a callback panics,
/// resets `REACTOR` to `Stopped`, deregisters/closes every active, pending, and stranded socket
/// FD first, and reschedules live streams without risking double-panic aborts while unwinding.
struct ReactorGuard {
    conns: HashMap<usize, ActiveSse>,
    pending_attach: VecDeque<PendingAttach>,
    active: bool,
}

impl Drop for ReactorGuard {
    fn drop(&mut self) {
        if self.active {
            teardown_reactor_on_error(&mut self.conns, &mut self.pending_attach);
            rune_core::task::idle();
        }
    }
}

/// Wakes `opencode-events-rune` and prunes superseded/closed retry timers so closed hubs and
/// replaced `streams::verify` epochs deregister and close their FDs immediately.
pub(super) fn on_stream_closed() {
    prune_waiters();
    let poller = {
        let state = lock_reactor();
        match &*state {
            ReactorState::Running { poller, .. } => Some(Arc::clone(poller)),
            ReactorState::Stopped => None,
        }
    };
    if let Some(poller) = poller {
        poller.notify().ok();
    }
}

pub(super) fn attach_to_reactor(
    connected: ConnectedSse,
    stream: Arc<streams::Stream>,
    epoch: u64,
    stream_state: StreamState,
    dial_wake_epoch: u64,
) {
    let item = PendingAttach { connected, stream, epoch, stream_state, dial_wake_epoch };
    let mut guard = lock_reactor();
    if !item.stream.live(item.epoch) { drop(guard); drop(item); return; }
    match &mut *guard {
        ReactorState::Running { poller, incoming } => {
            incoming.push_back(item);
            let notify = Arc::clone(poller);
            drop(guard);
            notify.notify().ok();
        }
        ReactorState::Stopped => {
            let Ok(poller) = polling::Poller::new() else {
                drop(guard);
                let PendingAttach { connected, stream, epoch, stream_state, dial_wake_epoch } = item;
                drop(connected);
                handle_failure(stream, epoch, stream_state, down(WireKind::Other("failed to create SSE poller".into())), dial_wake_epoch);
                return;
            };
            let poller = Arc::new(poller);
            let thread_poller = Arc::clone(&poller);
            let spawned = std::thread::Builder::new()
                .name("opencode-events-rune".to_owned())
                .stack_size(REACTOR_STACK_BYTES)
                .spawn(move || run_reactor(thread_poller));
            if let Err(err) = spawned {
                drop(guard);
                let PendingAttach { connected, stream, epoch, stream_state, dial_wake_epoch } = item;
                drop(connected);
                handle_failure(stream, epoch, stream_state, down(WireKind::Other(format!("failed to spawn opencode-events-rune: {err}"))), dial_wake_epoch);
                return;
            }
            let mut incoming = VecDeque::with_capacity(4);
            incoming.push_back(item);
            *guard = ReactorState::Running { poller, incoming };
            drop(guard);
        }
    }
}

fn run_reactor(poller: Arc<polling::Poller>) {
    let mut guard = ReactorGuard { conns: HashMap::new(), pending_attach: VecDeque::new(), active: true };
    let mut next_key: usize = 1;
    let mut events = std::num::NonZeroUsize::new(64).map_or_else(polling::Events::new, polling::Events::with_capacity);
    let mut idle = SseIdle::Clean { last: None };
    let mut to_remove: Vec<(usize, SseExit)> = Vec::new();
    let mut ready_events: Vec<(usize, bool, bool)> = Vec::new();
    let mut read_buf = vec![0u8; READ_BUF_BYTES];

    loop {
        {
            let mut state = lock_reactor();
            match &mut *state {
                ReactorState::Running { incoming, .. }
                    if incoming.is_empty() && guard.pending_attach.is_empty() && guard.conns.is_empty() =>
                {
                    *state = ReactorState::Stopped;
                    guard.active = false;
                    drop(state);
                    rune_core::task::idle();
                    return;
                }
                ReactorState::Running { incoming, .. } => guard.pending_attach.extend(incoming.drain(..)),
                ReactorState::Stopped => {
                    guard.active = false;
                    drop(state);
                    rune_core::task::idle();
                    return;
                }
            }
        }

        while let Some(pending) = guard.pending_attach.pop_front() {
            let _ = step_sse_idle(&mut idle, SseIdleEvent::Worked);
            if !pending.stream.live(pending.epoch) { continue; }
            // `polling` reserves `usize::MAX` as its internal `NOTIFY_KEY`.
            while next_key == usize::MAX || guard.conns.contains_key(&next_key) {
                next_key = next_key.wrapping_add(1);
            }
            let key = next_key;
            next_key = next_key.wrapping_add(1);
            let ConnectedSse { transport, leftover, chunk_state, handshake_deadline } = pending.connected;
            match PolledSocket::add(Arc::clone(&poller), transport, polling::Event::readable(key)) {
                Ok(sock) => {
                    guard.conns.insert(key, ActiveSse {
                        sock,
                        stream: pending.stream,
                        epoch: pending.epoch,
                        stream_state: pending.stream_state,
                        socket_state: SseSocketState::AwaitingConnected { deadline: handshake_deadline },
                        dial_wake_epoch: pending.dial_wake_epoch,
                        leftover,
                        chunk_state,
                        line_buf: SseLineBuffer::new(),
                        accumulator: FrameAccumulator::new(),
                        tls_write: TlsWriteState::Idle,
                        armed: ArmedInterest::Readable,
                        // Probe immediately so body bytes piggybacked onto the header read or TLS
                        // record (`server.connected`) deliver without waiting for an OS edge.
                        read_budget: ReadBudget::Continue,
                    });
                }
                Err((transport, err)) => {
                    drop(transport);
                    handle_failure(pending.stream, pending.epoch, pending.stream_state, down(read_failure(err)), pending.dial_wake_epoch);
                }
            }
        }

        for (key, readable, writable) in ready_events.drain(..) {
            let Some(conn) = guard.conns.get_mut(&key) else { continue };
            conn.armed = ArmedInterest::Disarmed;
            if !conn.stream.live(conn.epoch) {
                to_remove.push((key, SseExit::Closed));
                continue;
            }
            if writable && conn.tls_write == TlsWriteState::WantWrite {
                let _ = step_sse_idle(&mut idle, SseIdleEvent::Worked);
                if let Err(err) = flush_tls(conn) {
                    to_remove.push((key, SseExit::Failed(err)));
                    continue;
                }
                if conn.sock.is_tls() {
                    // Flushing TLS records may unblock buffered inbound plaintext.
                    conn.read_budget = ReadBudget::Continue;
                }
            }
            if readable || !writable {
                conn.read_budget = ReadBudget::Continue;
            }
        }
        remove_closed(&mut guard.conns, &mut to_remove, &mut idle);

        let sweep_now = Instant::now();
        for (&key, conn) in &mut guard.conns {
            if !conn.stream.live(conn.epoch) {
                to_remove.push((key, SseExit::Closed));
                continue;
            }
            let mut worked = false;
            if conn.read_budget == ReadBudget::Continue {
                let (did_work, exit) = drive_reads(conn, &mut read_buf);
                worked = did_work;
                if worked { let _ = step_sse_idle(&mut idle, SseIdleEvent::Worked); }
                if let Some(exit) = exit {
                    to_remove.push((key, exit));
                    continue;
                }
            }
            let check_now = if worked { Instant::now() } else { sweep_now };
            if conn.socket_state.step(SseSocketEvent::Tick { now: check_now }) == SseSocketEffect::TimedOut {
                to_remove.push((key, SseExit::Failed(down(WireKind::TimedOut))));
            }
        }
        remove_closed(&mut guard.conns, &mut to_remove, &mut idle);
        if guard.conns.is_empty() { continue; }

        for (&key, conn) in &mut guard.conns {
            let wanted = match conn.tls_write {
                TlsWriteState::Idle => ArmedInterest::Readable,
                TlsWriteState::WantWrite => ArmedInterest::ReadWrite,
            };
            if conn.armed != wanted {
                let ev = match wanted {
                    ArmedInterest::Readable => polling::Event::readable(key),
                    ArmedInterest::ReadWrite => polling::Event::all(key),
                    ArmedInterest::Disarmed => unreachable!(),
                };
                if let Err(err) = conn.sock.modify(ev) {
                    to_remove.push((key, SseExit::Failed(down(read_failure(err)))));
                } else {
                    conn.armed = wanted;
                }
            }
        }
        if !to_remove.is_empty() {
            remove_closed(&mut guard.conns, &mut to_remove, &mut idle);
            if guard.conns.is_empty() { continue; }
        }

        // Always poll so sibling sockets never starve when one socket hits `MAX_READS_PER_TURN`;
        // use a zero timeout when any socket still has buffered reads to continue immediately.
        let timeout = if guard.conns.values().any(|c| c.read_budget == ReadBudget::Continue) {
            Some(Duration::ZERO)
        } else {
            let now = Instant::now();
            let socket_wait = guard
                .conns
                .values()
                .map(|c| c.socket_state.deadline())
                .min()
                .map(|d| d.saturating_duration_since(now).max(MIN_WAIT_SLICE));
            match step_sse_idle(&mut idle, SseIdleEvent::Quiet { now }) {
                SseIdleStep::Collect => {
                    for conn in guard.conns.values_mut() {
                        conn.line_buf.shrink_idle();
                        conn.accumulator.shrink_idle();
                    }
                    rune_core::task::idle();
                    continue;
                }
                SseIdleStep::Wait(rem) => {
                    let idle_wait = rem.max(MIN_WAIT_SLICE);
                    Some(socket_wait.map_or(idle_wait, |sw| sw.min(idle_wait)))
                }
                SseIdleStep::Park => socket_wait,
            }
        };

        events.clear();
        match poller.wait(&mut events, timeout) {
            Ok(_) => {
                for ev in events.iter() { ready_events.push((ev.key, ev.readable, ev.writable)); }
            }
            Err(ref err) if err.kind() == ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

fn flush_tls(conn: &mut ActiveSse) -> Result<(), WireError> {
    match conn.sock.flush() {
        Ok(()) => {
            conn.tls_write = if conn.sock.tls_wants_write() { TlsWriteState::WantWrite } else { TlsWriteState::Idle };
            Ok(())
        }
        Err(ref err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
            conn.tls_write = TlsWriteState::WantWrite;
            Ok(())
        }
        Err(err) => Err(down(read_failure(err))),
    }
}

fn wake_if_needed(conn: &ActiveSse, needs_wake: bool) {
    // Gate on `!is_closed()` rather than `live(epoch)` so frames already enqueued into `inbox`
    // before a mid-batch `streams::verify` epoch takeover still wake `EventHub` to drain them.
    if needs_wake && !conn.stream.is_closed() {
        (conn.stream.wake)();
    }
}

fn drive_reads(conn: &mut ActiveSse, read_buf: &mut [u8]) -> (bool, Option<SseExit>) {
    let mut worked = false;
    let mut needs_wake = false;

    if !conn.leftover.is_empty() {
        worked = true;
        let leftover = std::mem::take(&mut conn.leftover);
        if let Some(exit) = feed_wire_bytes(conn, &leftover, &mut needs_wake) {
            wake_if_needed(conn, needs_wake);
            return (worked, Some(exit));
        }
    }
    if matches!(conn.chunk_state, ChunkState::Identity { remaining: Some(0) } | ChunkState::Eof) {
        wake_if_needed(conn, needs_wake);
        return (worked, Some(SseExit::Failed(down(WireKind::Dropped("the stream ended".into())))));
    }

    for _ in 0..MAX_READS_PER_TURN {
        if !conn.stream.live(conn.epoch) {
            wake_if_needed(conn, needs_wake);
            return (worked, Some(SseExit::Closed));
        }
        match conn.sock.read(read_buf) {
            Ok(0) => {
                wake_if_needed(conn, needs_wake);
                return (worked, Some(SseExit::Failed(down(WireKind::Dropped("the stream ended".into())))));
            }
            Ok(n) => {
                worked = true;
                if let Some(exit) = feed_wire_bytes(conn, &read_buf[..n], &mut needs_wake) {
                    wake_if_needed(conn, needs_wake);
                    return (worked, Some(exit));
                }
            }
            Err(ref err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(ref err) if err.kind() == ErrorKind::WouldBlock => {
                conn.tls_write = if conn.sock.tls_wants_write() { TlsWriteState::WantWrite } else { TlsWriteState::Idle };
                conn.read_budget = ReadBudget::Drained;
                wake_if_needed(conn, needs_wake);
                return (worked, None);
            }
            Err(err) => {
                wake_if_needed(conn, needs_wake);
                if !conn.stream.live(conn.epoch) { return (worked, Some(SseExit::Closed)); }
                return (worked, Some(SseExit::Failed(down(read_failure(err)))));
            }
        }
    }

    conn.read_budget = ReadBudget::Continue;
    wake_if_needed(conn, needs_wake);
    (worked, None)
}

fn feed_wire_bytes(conn: &mut ActiveSse, raw: &[u8], needs_wake: &mut bool) -> Option<SseExit> {
    let ActiveSse { chunk_state, line_buf, accumulator, stream, epoch, stream_state, socket_state, .. } = conn;
    let epoch = *epoch;
    let mut stop_exit: Option<SseExit> = None;

    let res = chunk_state.feed(raw, &mut |decoded| {
        if !stream.live(epoch) {
            stop_exit = Some(SseExit::Closed);
            return Ok(false);
        }
        if !decoded.is_empty() {
            let now = Instant::now();
            stream.heard(epoch, now);
            if socket_state.step(SseSocketEvent::BytesHeard { now }) == SseSocketEffect::TimedOut {
                return Err(down(WireKind::TimedOut));
            }
        }
        line_buf.feed(decoded, &mut |line| {
            if !stream.live(epoch) {
                stop_exit = Some(SseExit::Closed);
                return Ok(false);
            }
            if socket_state.step(SseSocketEvent::Tick { now: Instant::now() }) == SseSocketEffect::TimedOut {
                return Err(down(WireKind::TimedOut));
            }
            let event = match accumulator.step(line) {
                FrameOutcome::None => return Ok(true),
                FrameOutcome::Event(event) => event,
                FrameOutcome::Error(err) => return Err(err),
            };
            let idle_limit = stream.idle;
            match deliver_frame_effects(stream_state, event, &stream.inbox, || {
                let _ = socket_state.step(SseSocketEvent::Connected { now: Instant::now(), idle_limit });
            })? {
                FrameDelivery::InboxClosed => {
                    stream.close();
                    stop_exit = Some(SseExit::Closed);
                    Ok(false)
                }
                FrameDelivery::Delivered(sent) => {
                    if sent { *needs_wake = true; }
                    Ok(true)
                }
            }
        })
    });

    if let Some(exit) = stop_exit { return Some(exit); }
    match res {
        Ok(ChunkStep::Continue) => None,
        Ok(ChunkStep::Stopped) => Some(SseExit::Closed),
        Ok(ChunkStep::Eof) => Some(SseExit::Failed(down(WireKind::Dropped("the stream ended".into())))),
        Err(err) => Some(SseExit::Failed(err)),
    }
}

fn remove_closed(conns: &mut HashMap<usize, ActiveSse>, to_remove: &mut Vec<(usize, SseExit)>, idle: &mut SseIdle) {
    for (key, exit) in to_remove.drain(..) {
        if let Some(conn) = conns.remove(&key) {
            let _ = step_sse_idle(idle, SseIdleEvent::Worked);
            finish_conn(conn, exit);
        }
    }
}

fn finish_conn(mut conn: ActiveSse, exit: SseExit) {
    // Always deregister from the OS poller BEFORE closing/dropping the socket FD.
    conn.sock.delete();
    drop(conn.sock);
    match exit {
        SseExit::Closed => {
            stream_step(&mut conn.stream_state, StreamEvent::Closed);
        }
        SseExit::Failed(err) => {
            let wake_epoch = match conn.socket_state {
                SseSocketState::AwaitingConnected { .. } => conn.dial_wake_epoch,
                SseSocketState::Open { .. } => current_wake_epoch(),
            };
            handle_failure(conn.stream, conn.epoch, conn.stream_state, err, wake_epoch);
        }
    }
}

fn teardown_reactor_on_error(conns: &mut HashMap<usize, ActiveSse>, pending_attach: &mut VecDeque<PendingAttach>) {
    let stranded: Vec<PendingAttach> = {
        let mut state = lock_reactor();
        match std::mem::replace(&mut *state, ReactorState::Stopped) {
            ReactorState::Running { incoming, .. } => incoming.into_iter().collect(),
            ReactorState::Stopped => Vec::new(),
        }
    };

    // Deregister and close every active, pending, and stranded socket FD FIRST, before invoking
    // any external callbacks or scheduling retries.
    let mut failures = Vec::new();
    for (_, mut conn) in conns.drain() {
        conn.sock.delete();
        drop(conn.sock);
        if conn.stream.live(conn.epoch) {
            let wake_epoch = match conn.socket_state {
                SseSocketState::AwaitingConnected { .. } => conn.dial_wake_epoch,
                SseSocketState::Open { .. } => current_wake_epoch(),
            };
            failures.push(FailedStream {
                stream: conn.stream,
                epoch: conn.epoch,
                state: conn.stream_state,
                error: down(WireKind::Dropped("SSE reactor restarted".into())),
                dial_wake_epoch: wake_epoch,
            });
        } else {
            stream_step(&mut conn.stream_state, StreamEvent::Closed);
        }
    }
    for pending in pending_attach.drain(..).chain(stranded) {
        drop(pending.connected);
        if pending.stream.live(pending.epoch) {
            failures.push(FailedStream {
                stream: pending.stream,
                epoch: pending.epoch,
                state: pending.stream_state,
                error: down(WireKind::Dropped("SSE reactor restarted".into())),
                dial_wake_epoch: pending.dial_wake_epoch,
            });
        }
    }

    if failures.is_empty() {
        return;
    }
    if std::thread::panicking() {
        // Never invoke external `Waker` callbacks synchronously during panic unwind (a second
        // panic inside `Drop` would abort the whole process). Offload to the task pool instead.
        rune_core::task::spawn("opencode-sse-recover", move || notify_failures_isolated(failures)).ok();
    } else {
        notify_failures_isolated(failures);
    }
}
