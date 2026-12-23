//! Bidirectional stream & WebSocket upgrade pumping helpers for [`super::proxy::TunnelProxy`].

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::num::NonZeroUsize;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use rustc_hash::FxHashMap;

use super::super::framing::{is_http_101_response, write_status};
use super::super::http::{AbortHandle, AbortWaitLease};
use super::super::proxy_machine::{ReadEvent, ReadState};
use super::super::types::TUNNEL_CHUNK_BYTES;
use super::proxy::{MAX_WS_RESP_HEAD, POST_EOF_DRAIN_TIMEOUT, ProxyCtx};
use super::stream::UpstreamStream;
use crate::client::polled::PolledSocket;

/// Fallback blocking read slice when non-blocking mode or shared-poller setup is unavailable.
const CLIENT_POLL_SLICE: Duration = Duration::from_millis(500);
/// Initial bounded sleep when a non-blocking write hits `WouldBlock` without a working poller.
const WRITE_FALLBACK_MIN: Duration = Duration::from_millis(5);
/// Maximum bounded sleep when backpressured writes fall back off the shared poller.
const WRITE_FALLBACK_MAX: Duration = Duration::from_millis(25);
/// Initial event batch capacity for the shared `browser-tunnel-poller` thread.
const POLLER_EVENTS_CAP: usize = 64;
/// `polling` reserves `usize::MAX` as its internal wakeup key (`NOTIFY_KEY`).
const RESERVED_NOTIFY_KEY: usize = usize::MAX;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Lifecycle state of the single process-wide `browser-tunnel-poller` thread shared across all
/// local proxy clients so poller descriptors stay `O(1)` regardless of `MAX_TUNNELS`.
///
/// The thread starts lazily on the first registration, parks in `poller.wait(..., None)` at 0 Hz
/// while tunnels are idle, and exits cleanly once the last slot drops. If `Poller::new`, thread
/// spawn, or `poller.wait` fails, the reactor returns to `Stopped` (waking any active waiters into
/// their abort-aware fallback) so later registrations can recover once OS resources free up.
///
/// Lock order is strictly `slot.state -> abort.inner` (matching `ClientMux` and
/// `TransportController`). `REACTOR` is never nested with `slot.state` or `abort.inner`, and
/// `poller.wait` / `PolledSocket::add` / `PolledSocket::delete` always run without `REACTOR` held.
enum ReactorState {
    Stopped,
    Running {
        poller: Arc<polling::Poller>,
        slots: FxHashMap<usize, Weak<TunnelSlot>>,
    },
}

struct Reactor {
    next_key: usize,
    generation: u64,
    state: ReactorState,
}

static REACTOR: Mutex<Reactor> = Mutex::new(Reactor {
    next_key: 1,
    generation: 0,
    state: ReactorState::Stopped,
});

/// Reserves a slot key in `REACTOR` across `PolledSocket::add` so the poller thread cannot exit
/// as idle before the new slot attaches, and releases it on error or unwind.
struct KeyReservation {
    generation: u64,
    key: Option<usize>,
}

impl Drop for KeyReservation {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            remove_slot(self.generation, key);
        }
    }
}

fn alloc_key(next_key: &mut usize, slots: &FxHashMap<usize, Weak<TunnelSlot>>) -> Option<usize> {
    let start = *next_key;
    loop {
        let candidate = *next_key;
        *next_key = next_key.wrapping_add(1);
        if candidate != RESERVED_NOTIFY_KEY && !slots.contains_key(&candidate) {
            return Some(candidate);
        }
        if *next_key == start {
            return None;
        }
    }
}

fn acquire_poller_key() -> Option<(Arc<polling::Poller>, KeyReservation)> {
    let mut reactor = lock(&REACTOR);
    let Reactor { next_key, generation, state } = &mut *reactor;
    let (poller, current_gen, key) = match state {
        ReactorState::Running { poller, slots } => {
            let key = alloc_key(next_key, slots)?;
            slots.insert(key, Weak::new());
            (Arc::clone(poller), *generation, key)
        }
        ReactorState::Stopped => {
            let mut slots = FxHashMap::default();
            let key = alloc_key(next_key, &slots)?;
            let poller = Arc::new(polling::Poller::new().ok()?);
            let next_gen = generation.wrapping_add(1);
            let thread_poller = Arc::clone(&poller);
            std::thread::Builder::new()
                .name("browser-tunnel-poller".into())
                .spawn(move || run_poller(thread_poller, next_gen))
                .ok()?;
            slots.insert(key, Weak::new());
            *generation = next_gen;
            *state = ReactorState::Running { poller: Arc::clone(&poller), slots };
            (poller, next_gen, key)
        }
    };
    Some((poller, KeyReservation { generation: current_gen, key: Some(key) }))
}

fn attach_slot(reservation: &mut KeyReservation, slot: &Arc<TunnelSlot>) -> bool {
    let Some(key) = reservation.key else {
        return false;
    };
    let mut reactor = lock(&REACTOR);
    if reactor.generation == reservation.generation
        && let ReactorState::Running { slots, .. } = &mut reactor.state
        && let Some(entry) = slots.get_mut(&key)
    {
        *entry = Arc::downgrade(slot);
        reservation.key = None;
        return true;
    }
    false
}

fn remove_slot(generation: u64, key: usize) {
    let notify = {
        let mut reactor = lock(&REACTOR);
        if reactor.generation == generation
            && let ReactorState::Running { poller, slots } = &mut reactor.state
            && slots.remove(&key).is_some()
            && slots.is_empty()
        {
            Some(Arc::clone(poller))
        } else {
            None
        }
    };
    if let Some(poller) = notify {
        poller.notify().ok();
    }
}

/// Resets `REACTOR` to `Stopped` and wakes every remaining slot into its fallback if `run_poller`
/// exits due to a non-interrupt OS wait error or panic unwind.
struct PollerExitGuard {
    generation: u64,
    failed: bool,
}

fn fail_generation(generation: u64) {
    let (poller, stranded) = {
        let mut reactor = lock(&REACTOR);
        if reactor.generation != generation {
            return;
        }
        match std::mem::replace(&mut reactor.state, ReactorState::Stopped) {
            ReactorState::Running { poller, slots } => (poller, slots),
            ReactorState::Stopped => return,
        }
    };
    poller.notify().ok();
    for weak in stranded.into_values() {
        if let Some(slot) = weak.upgrade() {
            slot.mark_failed();
        }
    }
}

impl Drop for PollerExitGuard {
    fn drop(&mut self) {
        if self.failed {
            fail_generation(self.generation);
        }
    }
}

fn run_poller(poller: Arc<polling::Poller>, generation: u64) {
    let mut exit_guard = PollerExitGuard { generation, failed: true };
    let mut events = NonZeroUsize::new(POLLER_EVENTS_CAP)
        .map_or_else(polling::Events::new, polling::Events::with_capacity);
    let mut ready: Vec<(Arc<TunnelSlot>, bool, bool)> = Vec::new();

    loop {
        {
            let mut reactor = lock(&REACTOR);
            match &reactor.state {
                ReactorState::Running { slots, .. }
                    if reactor.generation == generation && !slots.is_empty() => {}
                _ => {
                    if reactor.generation == generation {
                        reactor.state = ReactorState::Stopped;
                    }
                    exit_guard.failed = false;
                    return;
                }
            }
        }
        events.clear();
        match poller.wait(&mut events, None) {
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return,
        }
        if events.is_empty() {
            continue;
        }
        {
            let reactor = lock(&REACTOR);
            if reactor.generation == generation
                && let ReactorState::Running { slots, .. } = &reactor.state
            {
                for ev in events.iter() {
                    if let Some(slot) = slots.get(&ev.key).and_then(Weak::upgrade) {
                        ready.push((slot, ev.readable, ev.writable));
                    }
                }
            }
        }
        for (slot, readable, writable) in ready.drain(..) {
            slot.notify_io(readable, writable);
        }
    }
}

#[derive(Clone, Copy)]
enum WaitDir {
    Read,
    Write,
}

#[derive(Clone, Copy)]
enum WaitOutcome {
    Ready,
    Aborted,
    Failed,
}

struct SlotState {
    want_read: bool,
    want_write: bool,
    read_ready: bool,
    write_ready: bool,
    failed: bool,
    polled: PolledSocket<Arc<TcpStream>, Arc<polling::Poller>>,
}

impl SlotState {
    fn rearm(&self, key: usize) -> std::io::Result<()> {
        self.polled.modify(polling::Event::new(key, self.want_read, self.want_write))
    }

    // `polling 3.11.0` IOCP `update_packet` can read `polling == false`, pause, and enqueue after
    // `run_poller` drains `pending_updates` and parks in `wait(..., None)`; wake it on Windows.
    #[cfg(windows)]
    fn rearm_cross_thread(&self, key: usize) -> std::io::Result<()> {
        self.rearm(key)?;
        self.polled.notify_poller()
    }

    #[cfg(not(windows))]
    fn rearm_cross_thread(&self, key: usize) -> std::io::Result<()> {
        self.rearm(key)
    }

    fn set_want(&mut self, dir: WaitDir, want: bool) {
        match dir {
            WaitDir::Read => self.want_read = want,
            WaitDir::Write => self.want_write = want,
        }
    }

    fn is_ready(&self, dir: WaitDir) -> bool {
        match dir {
            WaitDir::Read => self.read_ready,
            WaitDir::Write => self.write_ready,
        }
    }

    fn clear_ready(&mut self, dir: WaitDir) {
        match dir {
            WaitDir::Read => self.read_ready = false,
            WaitDir::Write => self.write_ready = false,
        }
    }

    fn fail_all(&mut self) {
        self.want_read = false;
        self.want_write = false;
        self.failed = true;
    }
}

/// One registered `Arc<TcpStream>` in the shared `browser-tunnel-poller`, merging concurrent read
/// and write readiness interest under a single monotonic key (avoiding duplicate-fd `EEXIST` on
/// `epoll`/`kqueue`/IOCP and keeping zero `unsafe` via [`PolledSocket`]).
struct TunnelSlot {
    generation: u64,
    key: usize,
    state: Mutex<SlotState>,
    cv: Condvar,
}

impl TunnelSlot {
    fn try_register(stream: Arc<TcpStream>) -> Option<Arc<Self>> {
        let (poller, mut reservation) = acquire_poller_key()?;
        let key = reservation.key?;
        let generation = reservation.generation;
        let polled = match PolledSocket::add(Arc::clone(&poller), stream, polling::Event::none(key)) {
            Ok(polled) => polled,
            Err((stream, err)) => {
                // If rollback `delete` also fails (e.g. `kqueue` leaving a stale entry in its
                // source set when `modify` fails), retire this reactor before `stream` drops.
                if err.kind() != ErrorKind::AlreadyExists
                    && matches!(poller.delete(stream.as_ref()), Err(del) if del.kind() != ErrorKind::NotFound)
                {
                    fail_generation(generation);
                }
                return None;
            }
        };
        #[cfg(windows)]
        if poller.notify().is_err() {
            return None;
        }
        let slot = Arc::new(Self {
            generation,
            key,
            state: Mutex::new(SlotState {
                want_read: false,
                want_write: false,
                read_ready: false,
                write_ready: false,
                failed: false,
                polled,
            }),
            cv: Condvar::new(),
        });
        if !attach_slot(&mut reservation, &slot) {
            return None;
        }
        Some(slot)
    }

    fn disarm_and_abort(&self, mut state: MutexGuard<'_, SlotState>, dir: WaitDir) -> WaitOutcome {
        state.set_want(dir, false);
        if state.rearm_cross_thread(self.key).is_err() && (state.want_read || state.want_write) {
            state.fail_all();
            drop(state);
            self.cv.notify_all();
        }
        WaitOutcome::Aborted
    }

    fn wait_ready(
        self: &Arc<Self>,
        dir: WaitDir,
        abort: &AbortHandle,
        abort_lease: &mut Option<AbortWaitLease>,
    ) -> WaitOutcome {
        let mut state = lock(&self.state);
        if state.failed {
            return WaitOutcome::Failed;
        }
        if abort.is_aborted() {
            return WaitOutcome::Aborted;
        }
        state.clear_ready(dir);
        state.set_want(dir, true);
        if state.rearm_cross_thread(self.key).is_err() {
            state.fail_all();
            drop(state);
            self.cv.notify_all();
            return WaitOutcome::Failed;
        }
        loop {
            if state.failed {
                state.set_want(dir, false);
                return WaitOutcome::Failed;
            }
            if state.is_ready(dir) {
                state.set_want(dir, false);
                return WaitOutcome::Ready;
            }
            if abort.is_aborted() {
                return self.disarm_and_abort(state, dir);
            }
            if abort_lease.is_none() {
                let weak = Arc::downgrade(self);
                let Some(lease) = abort.register_waiter(move || {
                    if let Some(slot) = weak.upgrade() {
                        drop(lock(&slot.state));
                        slot.cv.notify_all();
                    }
                }) else {
                    return self.disarm_and_abort(state, dir);
                };
                *abort_lease = Some(lease);
            }
            state = self.cv.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn notify_io(&self, readable: bool, writable: bool) {
        let bare_event = !readable && !writable;
        let readable = readable || bare_event;
        let writable = writable || bare_event;
        let wake = {
            let mut state = lock(&self.state);
            let mut wake = false;
            if readable && state.want_read {
                state.want_read = false;
                state.read_ready = true;
                wake = true;
            }
            if writable && state.want_write {
                state.want_write = false;
                state.write_ready = true;
                wake = true;
            }
            // `PollMode::Oneshot` disarms the whole socket on `epoll` and Windows IOCP/AFD when
            // either direction fires, so always re-arm any surviving waiter.
            if (state.want_read || state.want_write) && state.rearm(self.key).is_err() {
                state.fail_all();
                wake = true;
            }
            wake
        };
        if wake {
            self.cv.notify_all();
        }
    }

    fn mark_failed(&self) {
        let wake = {
            let mut state = lock(&self.state);
            if state.failed {
                false
            } else {
                let had_waiter = state.want_read || state.want_write;
                state.fail_all();
                had_waiter
            }
        };
        if wake {
            self.cv.notify_all();
        }
    }
}

impl Drop for TunnelSlot {
    fn drop(&mut self) {
        self.state.get_mut().unwrap_or_else(PoisonError::into_inner).polled.delete();
        remove_slot(self.generation, self.key);
    }
}

/// Abort-aware bounded sleeper used only when the shared poller is unavailable or fails mid-wait.
struct AbortSleep {
    gate: Arc<(Mutex<()>, Condvar)>,
    lease: Option<AbortWaitLease>,
}

impl Default for AbortSleep {
    fn default() -> Self {
        Self { gate: Arc::new((Mutex::new(()), Condvar::new())), lease: None }
    }
}

impl AbortSleep {
    fn wait(&mut self, abort: &AbortHandle, duration: Duration) -> bool {
        let guard = lock(&self.gate.0);
        if abort.is_aborted() {
            return false;
        }
        if self.lease.is_none() {
            let weak = Arc::downgrade(&self.gate);
            let Some(lease) = abort.register_waiter(move || {
                if let Some(gate) = weak.upgrade() {
                    drop(lock(&gate.0));
                    gate.1.notify_all();
                }
            }) else {
                return false;
            };
            self.lease = Some(lease);
        }
        drop(self.gate.1.wait_timeout(guard, duration).unwrap_or_else(PoisonError::into_inner));
        !abort.is_aborted()
    }
}

/// Write-readiness half of a bidirectional tunnel's shared [`TunnelSlot`], allowing
/// [`drain_remote_to_client`] to wait on `WouldBlock` without opening another poller or cloning
/// the socket descriptor.
pub(super) struct ClientWriteWait {
    slot: Arc<TunnelSlot>,
    abort_lease: Option<AbortWaitLease>,
}

enum ReadWaitMode {
    Blocking,
    Polled {
        slot: Arc<TunnelSlot>,
        abort_lease: Option<AbortWaitLease>,
    },
    Fallback(AbortSleep),
}

/// Switches a local proxy client socket into event-driven non-blocking reads backed by the shared
/// `browser-tunnel-poller` (falling back to `CLIENT_POLL_SLICE` read timeouts if poller setup
/// fails), restoring blocking mode on drop when `restore_blocking` is true.
pub(super) struct ClientReadWait<'a> {
    stream: &'a TcpStream,
    wait: ReadWaitMode,
    restore_blocking: bool,
}

impl<'a> ClientReadWait<'a> {
    pub(super) fn enter(stream: &'a TcpStream, abort: &AbortHandle, restore_blocking: bool) -> Option<Self> {
        Self::enter_inner(stream, || stream.try_clone().ok().map(Arc::new), abort, restore_blocking)
            .map(|(read, _)| read)
    }

    /// Registers a shared `Arc<TcpStream>` without calling `try_clone()`, returning both the read
    /// waiter and (when poller registration succeeded) its paired write waiter on the same slot.
    pub(super) fn enter_tunnel(
        stream: &'a Arc<TcpStream>,
        abort: &AbortHandle,
    ) -> Option<(Self, Option<ClientWriteWait>)> {
        Self::enter_inner(stream.as_ref(), || Some(Arc::clone(stream)), abort, false)
    }

    fn enter_inner(
        stream: &'a TcpStream,
        make_shared: impl FnOnce() -> Option<Arc<TcpStream>>,
        abort: &AbortHandle,
        restore_blocking: bool,
    ) -> Option<(Self, Option<ClientWriteWait>)> {
        if abort.is_aborted() {
            return None;
        }
        if stream.set_read_timeout(None).is_ok() && stream.set_nonblocking(true).is_ok() {
            if let Some(slot) = make_shared().and_then(TunnelSlot::try_register) {
                if abort.is_aborted() {
                    drop(slot);
                    if restore_blocking {
                        stream.set_nonblocking(false).ok();
                    }
                    return None;
                }
                let write_wait = ClientWriteWait { slot: Arc::clone(&slot), abort_lease: None };
                let read_wait = Self {
                    stream,
                    wait: ReadWaitMode::Polled { slot, abort_lease: None },
                    restore_blocking,
                };
                return Some((read_wait, Some(write_wait)));
            }
            stream.set_nonblocking(false).ok()?;
        }
        stream.set_read_timeout(Some(CLIENT_POLL_SLICE)).ok()?;
        Some((Self { stream, wait: ReadWaitMode::Blocking, restore_blocking: false }, None))
    }

    pub(super) fn read(
        &mut self,
        ctx: &ProxyCtx,
        client_id: u64,
        buf: &mut [u8],
        abort: &AbortHandle,
    ) -> Option<usize> {
        loop {
            let mut s = self.stream;
            match s.read(buf) {
                Ok(n) => return Some(n),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                    if ctx.is_expired(client_id) || abort.is_aborted() {
                        return None;
                    }
                    if e.kind() == ErrorKind::Interrupted {
                        continue;
                    }
                    let outcome = match &mut self.wait {
                        ReadWaitMode::Blocking => WaitOutcome::Ready,
                        ReadWaitMode::Polled { slot, abort_lease } => {
                            slot.wait_ready(WaitDir::Read, abort, abort_lease)
                        }
                        ReadWaitMode::Fallback(sleep) => {
                            if sleep.wait(abort, CLIENT_POLL_SLICE) {
                                WaitOutcome::Ready
                            } else {
                                WaitOutcome::Aborted
                            }
                        }
                    };
                    let keep_going = match outcome {
                        WaitOutcome::Ready => true,
                        WaitOutcome::Aborted => false,
                        WaitOutcome::Failed => {
                            self.wait = ReadWaitMode::Blocking;
                            let mut sleep = AbortSleep::default();
                            let ok = sleep.wait(abort, CLIENT_POLL_SLICE);
                            self.wait = ReadWaitMode::Fallback(sleep);
                            ok
                        }
                    };
                    if !keep_going || ctx.is_expired(client_id) || abort.is_aborted() {
                        return None;
                    }
                }
                Err(_) => return None,
            }
        }
    }
}

impl Drop for ClientReadWait<'_> {
    fn drop(&mut self) {
        self.wait = ReadWaitMode::Blocking;
        if self.restore_blocking {
            self.stream.set_nonblocking(false).ok();
        }
    }
}

fn write_all_abortable(
    stream: &TcpStream,
    write_wait: &mut Option<ClientWriteWait>,
    fallback: &mut Option<AbortSleep>,
    mut data: &[u8],
    abort: &AbortHandle,
) -> bool {
    let mut backoff = WRITE_FALLBACK_MIN;
    while !data.is_empty() {
        let mut s = stream;
        match s.write(data) {
            Ok(0) => return false,
            Ok(n) => {
                data = &data[n..];
                backoff = WRITE_FALLBACK_MIN;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {
                if abort.is_aborted() {
                    return false;
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if abort.is_aborted() {
                    return false;
                }
                let outcome = match write_wait.as_mut() {
                    Some(w) => w.slot.wait_ready(WaitDir::Write, abort, &mut w.abort_lease),
                    None => WaitOutcome::Failed,
                };
                match outcome {
                    WaitOutcome::Ready => {}
                    WaitOutcome::Aborted => return false,
                    WaitOutcome::Failed => {
                        *write_wait = None;
                        if !fallback.get_or_insert_with(AbortSleep::default).wait(abort, backoff) {
                            return false;
                        }
                        backoff = backoff.saturating_mul(2).min(WRITE_FALLBACK_MAX);
                    }
                }
                if abort.is_aborted() {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
    true
}

pub(super) enum WsHandshake {
    Upgraded,
    RejectedNot101,
    Closed,
}

pub(super) fn pump_bidirectional_stream(
    ctx: &ProxyCtx,
    client_id: u64,
    upstream: &UpstreamStream,
    prebuffered: &[u8],
    mut read_wait: ClientReadWait<'_>,
    abort: &AbortHandle,
) -> bool {
    if !prebuffered.is_empty() && upstream.write_all(prebuffered, abort).is_err() {
        return false;
    }
    let mut buf = vec![0u8; TUNNEL_CHUNK_BYTES];
    loop {
        match read_wait.read(ctx, client_id, &mut buf, abort) {
            Some(0) => {
                if ctx.is_expired(client_id) {
                    return false;
                }
                upstream.finish_write(abort).ok();
                return true;
            }
            Some(n) => {
                if upstream.write_all(&buf[..n], abort).is_err() {
                    return false;
                }
            }
            None => return false,
        }
    }
}

pub(super) fn await_ws_upgrade(
    upstream: &UpstreamStream,
    abort: &AbortHandle,
    client_write: &mut TcpStream,
) -> WsHandshake {
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 8192];
    loop {
        let Ok(n) = upstream.read(&mut tmp, abort) else {
            return WsHandshake::Closed;
        };
        if n > 0 {
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = &buf[..pos];
                let ok101 = is_http_101_response(head);
                if client_write.write_all(&buf).is_err() {
                    return WsHandshake::Closed;
                }
                return if ok101 { WsHandshake::Upgraded } else { WsHandshake::RejectedNot101 };
            }
            if buf.len() > MAX_WS_RESP_HEAD {
                write_status(client_write, "502 Bad Gateway").ok();
                return WsHandshake::Closed;
            }
        } else {
            if !buf.is_empty() {
                client_write.write_all(&buf).ok();
            }
            client_write.shutdown(Shutdown::Write).ok();
            return WsHandshake::Closed;
        }
    }
}

pub(super) fn drain_remote_to_client(
    ctx: &ProxyCtx,
    client_id: u64,
    upstream: &UpstreamStream,
    abort: &AbortHandle,
    client_write: &TcpStream,
    mut write_wait: Option<ClientWriteWait>,
) {
    let mut state = ReadState::Idle;
    let mut buf = vec![0u8; TUNNEL_CHUNK_BYTES];
    let mut fallback: Option<AbortSleep> = None;
    while state.step(ReadEvent::Pull) {
        match upstream.read(&mut buf, abort) {
            Ok(0) => {
                state.step(ReadEvent::Eof);
                client_write.shutdown(Shutdown::Write).ok();
                ctx.arm_post_eof(client_id, POST_EOF_DRAIN_TIMEOUT);
                break;
            }
            Ok(n) => {
                if !write_all_abortable(client_write, &mut write_wait, &mut fallback, &buf[..n], abort) {
                    state.step(ReadEvent::Destroyed);
                    client_write.shutdown(Shutdown::Both).ok();
                    ctx.arm_post_eof(client_id, Duration::ZERO);
                    break;
                }
                state.step(ReadEvent::Chunk);
            }
            Err(_) => {
                state.step(ReadEvent::Destroyed);
                client_write.shutdown(Shutdown::Both).ok();
                ctx.arm_post_eof(client_id, Duration::ZERO);
                break;
            }
        }
    }
}
