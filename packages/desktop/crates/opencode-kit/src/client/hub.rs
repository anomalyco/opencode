//! One event stream for several windows of one app: each window has its own serial fetch and
//! write queues (borrowing shared task-pool workers only when active, `connect_workers`), while
//! `/api/event` is read once per server
//! and every event, reconnect and stream error reaches whoever subscribed to its hub.

mod coalesce;

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rune_core::Waker;
use rune_core::task::Queue;
use rune_core::time::Instant;

pub use self::coalesce::{CoalesceOutcome, try_coalesce_delta, try_coalesce_stream_event};
use self::coalesce::{is_coalesce_barrier, try_coalesce_stream_event_from};
#[cfg(target_arch = "wasm32")]
use super::web::{WebStreamHandle, start_events as start_web_events};
#[cfg(not(target_arch = "wasm32"))]
use super::worker::start_events;
use super::worker::spawn_workers;
use super::{Incoming, Request, Server, Write};

/// Capacity above which a drained subscriber queue shrinks back down to [`SUB_QUEUE_SHRINK_FLOOR`].
const SUB_QUEUE_SHRINK_TRIGGER: usize = 64;
/// Retained capacity floor after shrinking an oversized subscriber queue.
const SUB_QUEUE_SHRINK_FLOOR: usize = 16;

/// Lock-free subscriber queue state bits stored in `AtomicU8`.
const QUEUE_NON_EMPTY: u8 = 1;
const QUEUE_TX_CLOSED: u8 = 2;

/// The shared event stream of one server. Natively, its stream multiplexes onto the process-wide
/// `opencode-events-rune` poller and deregisters/closes its socket FD immediately when dropped
/// (SSE heartbeats are filtered before sending; stream errors and reconnects also deliver through
/// the channel), fanning out directly on delivery with no intermediate fan-out thread.
pub struct EventHub {
    base: String,
    fan: Arc<Mutex<Fan>>,
    #[cfg(not(target_arch = "wasm32"))]
    stream: Option<Arc<super::streams::Stream>>,
    #[cfg(target_arch = "wasm32")]
    stream: Option<WebStreamHandle>,
}

/// Where a hub's stream goes.
enum Fan {
    /// To these subscribers, each woken once per batch. On native targets `inbox` is stored here
    /// so `EventHub::drop` disconnects the sender immediately and stream delivery drains it
    /// in-order under the mutex without a dedicated `opencode-events-fan` thread.
    Open {
        subs: Vec<Sub>,
        #[cfg(not(target_arch = "wasm32"))]
        inbox: Receiver<Incoming>,
    },
    /// Nowhere: the hub dropped, its inbox closed, and its socket closes on the shared poller.
    Closed,
}

/// Outcome of pushing a message or batch into one subscriber's coalescing queue.
enum SendOutcome {
    Sent,
    Quiet,
    Closed,
}

/// Wakers collected under the `fan` mutex and invoked after releasing it (inline for 0 or 1
/// subscriber so the common single-window path allocates nothing).
enum Wakes {
    None,
    One(Waker),
    Many(Vec<Waker>),
}

impl Wakes {
    fn push(&mut self, wake: Waker) {
        match std::mem::replace(self, Self::None) {
            Self::None => *self = Self::One(wake),
            Self::One(first) => *self = Self::Many(vec![first, wake]),
            Self::Many(mut list) => {
                list.push(wake);
                *self = Self::Many(list);
            }
        }
    }

    fn wake_all(self) {
        match self {
            Self::None => {}
            Self::One(w) => w(),
            Self::Many(list) => {
                for w in list {
                    w();
                }
            }
        }
    }
}

struct SubQueue {
    items: VecDeque<Incoming>,
    /// Earliest index in `items` eligible for coalescing; bumped to `items.len()` whenever a
    /// filtered-out barrier message passes this subscription so snapshots on opposite sides of a
    /// barrier never collapse together.
    coalesce_floor: usize,
    /// Set by `EventReceiver::drop` so `EventHub` prunes dead subscribers on the next send.
    rx_closed: bool,
    /// Set by `Sub::drop` (when `EventHub` closes) so `try_recv` returns `Disconnected`.
    tx_closed: bool,
}

impl SubQueue {
    fn state_bits(&self) -> u8 {
        let mut bits = if self.items.is_empty() { 0 } else { QUEUE_NON_EMPTY };
        if self.tx_closed {
            bits |= QUEUE_TX_CLOSED;
        }
        bits
    }
}

/// Coalescing subscriber queue returned by [`EventHub::subscribe`] and [`EventHub::subscribe_to`].
///
/// Consecutive same-key text/reasoning deltas and `session.tool.progress` snapshots coalesce in
/// place even while the consumer window is busy, minimized, or parked on another server, dropping
/// superseded payloads outside the queue lock.
pub struct EventReceiver {
    queue: Arc<Mutex<SubQueue>>,
    state: Arc<AtomicU8>,
}

/// Non-blocking draining iterator over queued items in an [`EventReceiver`].
pub struct EventTryIter<'a> {
    rx: &'a EventReceiver,
}

impl Iterator for EventTryIter<'_> {
    type Item = Incoming;

    fn next(&mut self) -> Option<Self::Item> {
        self.rx.try_recv().ok()
    }
}

impl EventReceiver {
    /// Lock-free O(1) readiness probe.
    #[inline]
    pub fn has_pending(&self) -> bool {
        (self.state.load(Ordering::Acquire) & QUEUE_NON_EMPTY) != 0
    }

    /// Pops the oldest queued item without blocking, returning [`TryRecvError::Disconnected`]
    /// once the owning [`EventHub`] has closed and all buffered items have been drained.
    pub fn try_recv(&self) -> Result<Incoming, TryRecvError> {
        let bits = self.state.load(Ordering::Acquire);
        if (bits & QUEUE_NON_EMPTY) == 0 {
            return Err(if (bits & QUEUE_TX_CLOSED) != 0 {
                TryRecvError::Disconnected
            } else {
                TryRecvError::Empty
            });
        }
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let item = q.items.pop_front();
        q.coalesce_floor = q.coalesce_floor.saturating_sub(1);
        let empty = q.items.is_empty();
        if empty && q.items.capacity() > SUB_QUEUE_SHRINK_TRIGGER {
            q.items.shrink_to(SUB_QUEUE_SHRINK_FLOOR);
        }
        let tx_closed = q.tx_closed;
        self.state.store(q.state_bits(), Ordering::Release);
        match item {
            Some(m) => Ok(m),
            None => Err(if tx_closed { TryRecvError::Disconnected } else { TryRecvError::Empty }),
        }
    }

    /// Non-blocking iterator draining currently queued items in FIFO order.
    pub fn try_iter(&self) -> EventTryIter<'_> {
        EventTryIter { rx: self }
    }

    /// Drains up to `limit` queued items into `dst`, coalescing with already-buffered entries in
    /// `dst` via [`try_coalesce_stream_event`]. Superseded items are pushed onto `dropped` instead
    /// of being freed under the queue lock. Returns `(drained_count, has_more)`.
    pub fn drain_coalesced_into(
        &self,
        dst: &mut VecDeque<Incoming>,
        limit: usize,
        dropped: &mut Vec<Incoming>,
    ) -> (usize, bool) {
        let non_empty = self.has_pending();
        if limit == 0 || !non_empty {
            return (0, non_empty);
        }
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let mut drained = 0usize;
        let mut dst_floor = 0usize;
        while drained < limit
            && let Some(m) = q.items.pop_front()
        {
            let floor_before = q.coalesce_floor;
            q.coalesce_floor = floor_before.saturating_sub(1);
            drained += 1;
            match try_coalesce_stream_event_from(dst, m, dst_floor) {
                CoalesceOutcome::Coalesced(old) => dropped.push(old),
                CoalesceOutcome::Unchanged(m) => dst.push_back(m),
            }
            if floor_before == 1 {
                dst_floor = dst.len();
            }
        }
        let more = !q.items.is_empty();
        if !more && q.items.capacity() > SUB_QUEUE_SHRINK_TRIGGER {
            q.items.shrink_to(SUB_QUEUE_SHRINK_FLOOR);
        }
        self.state.store(q.state_bits(), Ordering::Release);
        (drained, more)
    }

    /// Non-blocking approximate heap bytes retained by queued items (for export-time attribution).
    pub fn estimated_bytes_dedup(&self, seen: &mut HashSet<usize>) -> usize {
        let Ok(q) = self.queue.try_lock() else {
            return 0;
        };
        q.items
            .capacity()
            .saturating_mul(std::mem::size_of::<Incoming>())
            .saturating_add(q.items.iter().fold(0usize, |acc, m| acc.saturating_add(m.heap_bytes_dedup(seen))))
    }
}

impl Drop for EventReceiver {
    fn drop(&mut self) {
        let drained = {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.rx_closed = true;
            q.coalesce_floor = 0;
            let items = std::mem::take(&mut q.items);
            self.state.store(q.state_bits(), Ordering::Release);
            items
        };
        drop(drained);
    }
}

/// One subscriber: its coalescing queue, its waker, and the one event type it takes, if it takes
/// only one.
struct Sub {
    queue: Arc<Mutex<SubQueue>>,
    state: Arc<AtomicU8>,
    wake: Waker,
    only: Option<&'static str>,
}

impl Drop for Sub {
    fn drop(&mut self) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.tx_closed = true;
        self.state.store(q.state_bits(), Ordering::Release);
    }
}

impl Sub {
    fn wants(&self, m: &Incoming) -> bool {
        self.only.is_none_or(|ty| {
            matches!(m, Incoming::Event { ty: t, .. } if t == ty)
                || (ty == "session.tool.progress" && matches!(m, Incoming::ToolProgress { .. }))
                || matches!(m, Incoming::ToolEvent(ev) if ev.event_type() == ty)
        })
    }

    /// Records a barrier on a filtered subscription (`only.is_some()`) when a non-matching
    /// lifecycle/completion/delete message passes by so unread snapshots on opposite sides of the
    /// barrier never collapse together.
    fn note_barrier(&self) {
        if (self.state.load(Ordering::Acquire) & QUEUE_NON_EMPTY) == 0 {
            return;
        }
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.coalesce_floor = q.items.len();
    }

    fn push_locked(q: &mut SubQueue, state: &AtomicU8, m: Incoming, retired: &mut Vec<Incoming>) {
        let floor = q.coalesce_floor;
        match try_coalesce_stream_event_from(&mut q.items, m, floor) {
            CoalesceOutcome::Coalesced(old) => retired.push(old),
            CoalesceOutcome::Unchanged(m) => q.items.push_back(m),
        }
        state.store(q.state_bits(), Ordering::Release);
    }

    fn send_one_cloned(&self, m: &Incoming, retired: &mut Vec<Incoming>) -> SendOutcome {
        if !self.wants(m) {
            if self.only.is_some() && is_coalesce_barrier(m) {
                self.note_barrier();
            }
            return SendOutcome::Quiet;
        }
        let cloned = m.clone();
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.rx_closed {
            drop(q);
            retired.push(cloned);
            return SendOutcome::Closed;
        }
        Self::push_locked(&mut q, &self.state, cloned, retired);
        SendOutcome::Sent
    }

    fn send_one_owned(&self, m: Incoming, retired: &mut Vec<Incoming>) -> SendOutcome {
        if !self.wants(&m) {
            if self.only.is_some() && is_coalesce_barrier(&m) {
                self.note_barrier();
            }
            retired.push(m);
            return SendOutcome::Quiet;
        }
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.rx_closed {
            drop(q);
            retired.push(m);
            return SendOutcome::Closed;
        }
        Self::push_locked(&mut q, &self.state, m, retired);
        SendOutcome::Sent
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn send_cloned(&self, batch: &VecDeque<Incoming>, any_barrier: bool, retired: &mut Vec<Incoming>) -> SendOutcome {
        if !batch.iter().any(|m| self.wants(m)) {
            if self.only.is_some() && any_barrier {
                self.note_barrier();
            }
            return SendOutcome::Quiet;
        }
        if self.only.is_none() {
            let cloned: Vec<Incoming> = batch.iter().cloned().collect();
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if q.rx_closed {
                drop(q);
                retired.extend(cloned);
                return SendOutcome::Closed;
            }
            for m in cloned {
                Self::push_locked(&mut q, &self.state, m, retired);
            }
            return SendOutcome::Sent;
        }
        // Filtered subscriber: preserve exact positions of filtered-out barriers between wanted items.
        let mut steps: Vec<Option<Incoming>> = Vec::new();
        for m in batch {
            if self.wants(m) {
                steps.push(Some(m.clone()));
            } else if is_coalesce_barrier(m) && !matches!(steps.last(), Some(None)) {
                steps.push(None);
            }
        }
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.rx_closed {
            drop(q);
            retired.extend(steps.into_iter().flatten());
            return SendOutcome::Closed;
        }
        for step in steps {
            match step {
                Some(m) => Self::push_locked(&mut q, &self.state, m, retired),
                None => q.coalesce_floor = q.items.len(),
            }
        }
        SendOutcome::Sent
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn send_owned(&self, batch: VecDeque<Incoming>, retired: &mut Vec<Incoming>) -> SendOutcome {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.rx_closed {
            drop(q);
            retired.extend(batch);
            return SendOutcome::Closed;
        }
        let mut sent = false;
        for m in batch {
            if self.wants(&m) {
                Self::push_locked(&mut q, &self.state, m, retired);
                sent = true;
            } else {
                if self.only.is_some() && is_coalesce_barrier(&m) {
                    q.coalesce_floor = q.items.len();
                }
                retired.push(m);
            }
        }
        if sent { SendOutcome::Sent } else { SendOutcome::Quiet }
    }
}

fn close_fan(fan: &Mutex<Fan>) {
    // Drop the previous `Fan` (`inbox`, `Sub`s marking `tx_closed`, and wakers) outside the lock
    // so no `Drop` implementation can re-enter `fan`.
    let old = {
        let mut guard = fan.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *guard, Fan::Closed)
    };
    drop(old);
}

impl EventHub {
    /// Opens `server`'s event stream, dropped and reopened after `idle` of silence.
    pub fn start(server: Server, idle: Duration) -> EventHub {
        let (events, inbox) = channel();
        let base = server.base.clone();
        // The page has no threads: the stream is a task on its event loop, and Rune drains what
        // it heard to the subscribers.
        #[cfg(target_arch = "wasm32")]
        let (fan, stream) = {
            let fan = Arc::new(Mutex::new(Fan::Open { subs: Vec::new() }));
            let to = fan.clone();
            let wake: Waker = Arc::new(|| {});
            if let Err(e) = rune_core::task::serve("opencode-events-fan", inbox, move |m| fan_one(m, &to)) {
                eprintln!("opencode-kit: couldn't start opencode-events-fan task: {e}");
                close_fan(&fan);
                (fan, None)
            } else {
                let stream = start_web_events(&server, idle, &events, &wake);
                (fan, Some(stream))
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        let (fan, stream) = {
            let fan = Arc::new(Mutex::new(Fan::Open { subs: Vec::new(), inbox }));
            let to = fan.clone();
            let wake: Waker = Arc::new(move || drain_fan(&to));
            match start_events(&server, idle, &events, &wake) {
                Ok(stream) => (fan, Some(stream)),
                Err(e) => {
                    eprintln!("opencode-kit: couldn't start opencode-events task: {e}");
                    close_fan(&fan);
                    (fan, None)
                }
            }
        };
        EventHub { base, fan, stream }
    }

    /// The server whose stream this is.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// Everything the stream says from now on, with `wake` called once per batch.
    pub fn subscribe(&self, wake: Waker) -> EventReceiver {
        self.add(wake, None)
    }

    /// Only the stream's events of type `ty` from now on, with `wake` called once per batch that
    /// has one: for a reader that answers them sooner than a window's next frame. Its main
    /// subscription still gets them too.
    pub fn subscribe_to(&self, ty: &'static str, wake: Waker) -> EventReceiver {
        self.add(wake, Some(ty))
    }

    fn add(&self, wake: Waker, only: Option<&'static str>) -> EventReceiver {
        let queue = Arc::new(Mutex::new(SubQueue {
            items: VecDeque::new(),
            coalesce_floor: 0,
            rx_closed: false,
            tx_closed: false,
        }));
        let state = Arc::new(AtomicU8::new(0));
        let sub = Sub { queue: Arc::clone(&queue), state: Arc::clone(&state), wake, only };
        #[cfg(not(target_arch = "wasm32"))]
        let (wakes, dead, retired, dropped_sub) = {
            let mut guard = self.fan.lock().unwrap_or_else(|e| e.into_inner());
            match &mut *guard {
                Fan::Open { subs, inbox } => {
                    let (wakes, dead, retired) = flush_inbox(subs, inbox);
                    subs.push(sub);
                    (wakes, dead, retired, None)
                }
                Fan::Closed => (Wakes::None, Vec::new(), Vec::new(), Some(sub)),
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            drop(dropped_sub);
            drop(retired);
            drop(dead);
            wakes.wake_all();
        }
        #[cfg(target_arch = "wasm32")]
        {
            let dropped_sub = {
                let mut guard = self.fan.lock().unwrap_or_else(|e| e.into_inner());
                match &mut *guard {
                    Fan::Open { subs } => {
                        subs.push(sub);
                        None
                    }
                    Fan::Closed => Some(sub),
                }
            };
            drop(dropped_sub);
        }
        EventReceiver { queue, state }
    }
}

impl Drop for EventHub {
    fn drop(&mut self) {
        close_fan(&self.fan);
        if let Some(stream) = self.stream.take() {
            stream.close();
            #[cfg(not(target_arch = "wasm32"))]
            super::sse_reactor::on_stream_closed();
        }
    }
}

/// The key a stream event's data carries the time the hub heard it under, in microseconds from
/// the process's first hub (`heard_at` reads it back), for timing an event to the frame that
/// shows it.
pub const HUB_AT: &str = "hubAt";

static EPOCH: OnceLock<Instant> = OnceLock::new();

/// When the hub heard stream event `data`.
pub fn heard_at(data: &serde_json::Value) -> Option<Instant> {
    Some(*EPOCH.get()? + Duration::from_micros(data[HUB_AT].as_u64()?))
}

fn stamp_heard(m: &mut Incoming, heard: u64) {
    if let Incoming::Event { data, .. } = m
        && let Some(map) = data.as_object_mut()
    {
        map.insert(HUB_AT.into(), heard.into());
    }
}

/// Non-blocking fan-out of one message across `subs`, moving ownership into the last subscriber
/// that wants `m` (so filtered tail subscribers like `express` do not force the main subscriber to
/// clone) while recording coalescing barriers on skipped filtered subscribers.
fn deliver_one(subs: &mut Vec<Sub>, m: Incoming) -> (Wakes, Vec<Sub>, Vec<Incoming>) {
    let mut retired = Vec::new();
    let barrier = is_coalesce_barrier(&m);
    let Some(mut last_want) = subs.iter().rposition(|s| s.wants(&m)) else {
        if barrier {
            for sub in subs.iter() {
                if sub.only.is_some() {
                    sub.note_barrier();
                }
            }
        }
        retired.push(m);
        return (Wakes::None, Vec::new(), retired);
    };
    let mut wakes = Wakes::None;
    let mut dead = Vec::new();
    let mut i = 0;
    while i < last_want {
        match subs[i].send_one_cloned(&m, &mut retired) {
            SendOutcome::Sent => {
                wakes.push(subs[i].wake.clone());
                i += 1;
            }
            SendOutcome::Quiet => i += 1,
            SendOutcome::Closed => {
                dead.push(subs.remove(i));
                last_want -= 1;
            }
        }
    }
    let tail_start = match subs[last_want].send_one_owned(m, &mut retired) {
        SendOutcome::Sent => {
            wakes.push(subs[last_want].wake.clone());
            last_want + 1
        }
        SendOutcome::Quiet => last_want + 1,
        SendOutcome::Closed => {
            dead.push(subs.remove(last_want));
            last_want
        }
    };
    if barrier {
        for sub in subs.iter().skip(tail_start) {
            if sub.only.is_some() {
                sub.note_barrier();
            }
        }
    }
    (wakes, dead, retired)
}

/// Non-blocking fan-out of a batch across `subs`, moving ownership into the last subscriber that
/// matches at least one message in `batch` while preserving coalescing barriers on filtered subs.
#[cfg(not(target_arch = "wasm32"))]
fn deliver_batch(
    subs: &mut Vec<Sub>,
    batch: VecDeque<Incoming>,
    mut retired: Vec<Incoming>,
) -> (Wakes, Vec<Sub>, Vec<Incoming>) {
    let any_barrier = batch.iter().any(is_coalesce_barrier);
    let Some(mut last_want) = subs.iter().rposition(|s| batch.iter().any(|m| s.wants(m))) else {
        if any_barrier {
            for sub in subs.iter() {
                if sub.only.is_some() {
                    sub.note_barrier();
                }
            }
        }
        retired.extend(batch);
        return (Wakes::None, Vec::new(), retired);
    };
    let mut wakes = Wakes::None;
    let mut dead = Vec::new();
    let mut i = 0;
    while i < last_want {
        match subs[i].send_cloned(&batch, any_barrier, &mut retired) {
            SendOutcome::Sent => {
                wakes.push(subs[i].wake.clone());
                i += 1;
            }
            SendOutcome::Quiet => i += 1,
            SendOutcome::Closed => {
                dead.push(subs.remove(i));
                last_want -= 1;
            }
        }
    }
    let tail_start = match subs[last_want].send_owned(batch, &mut retired) {
        SendOutcome::Sent => {
            wakes.push(subs[last_want].wake.clone());
            last_want + 1
        }
        SendOutcome::Quiet => last_want + 1,
        SendOutcome::Closed => {
            dead.push(subs.remove(last_want));
            last_want
        }
    };
    if any_barrier {
        for sub in subs.iter().skip(tail_start) {
            if sub.only.is_some() {
                sub.note_barrier();
            }
        }
    }
    (wakes, dead, retired)
}

/// Drains `inbox` into `subs` under the `fan` mutex; every subscriber uses an in-memory coalescing
/// queue, so sending never blocks the SSE reader. Returned wakers, removed subscribers, and
/// superseded payloads are run and dropped only after the caller releases the lock.
#[cfg(not(target_arch = "wasm32"))]
fn flush_inbox(subs: &mut Vec<Sub>, inbox: &Receiver<Incoming>) -> (Wakes, Vec<Sub>, Vec<Incoming>) {
    let Ok(mut first) = inbox.try_recv() else {
        return (Wakes::None, Vec::new(), Vec::new());
    };
    if subs.is_empty() {
        let mut retired = Vec::new();
        retired.push(first);
        retired.extend(inbox.try_iter());
        return (Wakes::None, Vec::new(), retired);
    }
    let epoch = *EPOCH.get_or_init(Instant::now);
    let heard = epoch.elapsed().as_micros() as u64;
    stamp_heard(&mut first, heard);
    match inbox.try_recv() {
        Err(_) => deliver_one(subs, first),
        Ok(second) => {
            let mut batch = VecDeque::with_capacity(4);
            let mut retired = Vec::new();
            batch.push_back(first);
            for m in std::iter::once(second).chain(inbox.try_iter()) {
                match try_coalesce_stream_event(&mut batch, m) {
                    CoalesceOutcome::Coalesced(dropped) => retired.push(dropped),
                    CoalesceOutcome::Unchanged(mut m) => {
                        stamp_heard(&mut m, heard);
                        batch.push_back(m);
                    }
                }
            }
            deliver_batch(subs, batch, retired)
        }
    }
}

/// Direct delivery hook invoked by `opencode-events` (and `opencode-verify`) after pushing onto
/// the hub's channel.
#[cfg(not(target_arch = "wasm32"))]
fn drain_fan(fan: &Mutex<Fan>) {
    let (wakes, dead, retired) = {
        let mut guard = fan.lock().unwrap_or_else(|e| e.into_inner());
        let Fan::Open { subs, inbox } = &mut *guard else { return };
        flush_inbox(subs, inbox)
    };
    drop(retired);
    drop(dead);
    wakes.wake_all();
}

/// [`drain_fan`] for one message, on the web, where Rune drains the stream's channel.
#[cfg(target_arch = "wasm32")]
fn fan_one(mut m: Incoming, fan: &Mutex<Fan>) -> std::ops::ControlFlow<()> {
    let epoch = *EPOCH.get_or_init(Instant::now);
    stamp_heard(&mut m, epoch.elapsed().as_micros() as u64);
    let (wakes, dead, retired) = {
        let mut guard = fan.lock().unwrap_or_else(|e| e.into_inner());
        let Fan::Open { subs } = &mut *guard else { return std::ops::ControlFlow::Break(()) };
        deliver_one(subs, m)
    };
    drop(retired);
    drop(dead);
    wakes.wake_all();
    std::ops::ControlFlow::Continue(())
}

/// [`super::connect_with_idle`] for one window of several: its own serial fetch and write queues
/// (zero dedicated idle threads), answering into the receiver; the event stream comes from its
/// server's [`EventHub`].
pub fn connect_workers(server: Server, wake: Waker) -> (Queue<Request>, Queue<Write>, Receiver<Incoming>) {
    let (inbox_tx, inbox) = channel();
    let (req_tx, write_tx) = spawn_workers(&server, &inbox_tx, &wake);
    (req_tx, write_tx, inbox)
}
