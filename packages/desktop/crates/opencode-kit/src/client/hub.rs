//! One event stream for several windows of one app: each window has its own serial fetch and
//! write queues (borrowing shared task-pool workers only when active, `connect_workers`), while
//! `/api/event` is read once per server
//! and every event, reconnect and stream error reaches whoever subscribed to its hub.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rune_core::Waker;
use rune_core::task::Queue;
use rune_core::time::Instant;

#[cfg(target_arch = "wasm32")]
use super::worker::read_events;
#[cfg(not(target_arch = "wasm32"))]
use super::worker::start_events;
use super::worker::spawn_workers;
use super::{Incoming, Request, Server, Write};

/// The shared event stream of one server. Natively, its stream multiplexes onto the process-wide
/// `opencode-events-rune` poller and deregisters/closes its socket FD immediately when dropped
/// (SSE heartbeats are filtered before sending; stream errors and reconnects also deliver through
/// the channel), fanning out directly on delivery with no intermediate fan-out thread.
pub struct EventHub {
    base: String,
    fan: Arc<Mutex<Fan>>,
    #[cfg(not(target_arch = "wasm32"))]
    stream: Option<Arc<super::streams::Stream>>,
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

/// Outcome of pushing a message or batch into one subscriber's unbounded channel.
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

/// One subscriber: its channel, its waker, and the one event type it takes, if it takes only one.
struct Sub {
    tx: Sender<Incoming>,
    wake: Waker,
    only: Option<&'static str>,
}

impl Sub {
    fn wants(&self, m: &Incoming) -> bool {
        self.only.is_none_or(|ty| matches!(m, Incoming::Event { ty: t, .. } if t == ty))
    }

    fn send_one_cloned(&self, m: &Incoming) -> SendOutcome {
        if !self.wants(m) {
            return SendOutcome::Quiet;
        }
        if self.tx.send(m.clone()).is_err() { SendOutcome::Closed } else { SendOutcome::Sent }
    }

    fn send_one_owned(&self, m: Incoming) -> SendOutcome {
        if !self.wants(&m) {
            return SendOutcome::Quiet;
        }
        if self.tx.send(m).is_err() { SendOutcome::Closed } else { SendOutcome::Sent }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn send_cloned(&self, batch: &[Incoming]) -> SendOutcome {
        let mut sent = false;
        for m in batch.iter().filter(|m| self.wants(m)) {
            if self.tx.send(m.clone()).is_err() {
                return SendOutcome::Closed;
            }
            sent = true;
        }
        if sent { SendOutcome::Sent } else { SendOutcome::Quiet }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn send_owned(&self, batch: Vec<Incoming>) -> SendOutcome {
        let mut sent = false;
        for m in batch {
            if self.wants(&m) {
                if self.tx.send(m).is_err() {
                    return SendOutcome::Closed;
                }
                sent = true;
            }
        }
        if sent { SendOutcome::Sent } else { SendOutcome::Quiet }
    }
}

fn close_fan(fan: &Mutex<Fan>) {
    // Drop the previous `Fan` (`inbox` and any subscriber wakers) outside the lock so no `Drop`
    // implementation can re-enter `fan`.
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
        let fan = {
            let fan = Arc::new(Mutex::new(Fan::Open { subs: Vec::new() }));
            let to = fan.clone();
            let wake: Waker = Arc::new(|| {});
            if let Err(e) = rune_core::task::serve("opencode-events-fan", inbox, move |m| fan_one(m, &to)) {
                eprintln!("opencode-kit: couldn't start opencode-events-fan task: {e}");
                close_fan(&fan);
            } else {
                read_events(&server, idle, &events, &wake);
            }
            fan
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
        EventHub {
            base,
            fan,
            #[cfg(not(target_arch = "wasm32"))]
            stream,
        }
    }

    /// The server whose stream this is.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// Everything the stream says from now on, with `wake` called once per batch.
    pub fn subscribe(&self, wake: Waker) -> Receiver<Incoming> {
        self.add(wake, None)
    }

    /// Only the stream's events of type `ty` from now on, with `wake` called once per batch that
    /// has one: for a reader that answers them sooner than a window's next frame. Its main
    /// subscription still gets them too.
    pub fn subscribe_to(&self, ty: &'static str, wake: Waker) -> Receiver<Incoming> {
        self.add(wake, Some(ty))
    }

    fn add(&self, wake: Waker, only: Option<&'static str>) -> Receiver<Incoming> {
        let (tx, rx) = channel();
        #[cfg(not(target_arch = "wasm32"))]
        let (wakes, dead) = {
            let mut guard = self.fan.lock().unwrap_or_else(|e| e.into_inner());
            match &mut *guard {
                Fan::Open { subs, inbox } => {
                    let out = flush_inbox(subs, inbox);
                    subs.push(Sub { tx, wake, only });
                    out
                }
                Fan::Closed => (Wakes::None, Vec::new()),
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            drop(dead);
            wakes.wake_all();
        }
        #[cfg(target_arch = "wasm32")]
        if let Fan::Open { subs } = &mut *self.fan.lock().unwrap_or_else(|e| e.into_inner()) {
            subs.push(Sub { tx, wake, only });
        }
        rx
    }
}

impl Drop for EventHub {
    fn drop(&mut self) {
        close_fan(&self.fan);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(stream) = self.stream.take() {
            stream.close();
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

/// Merges adjacent `session.text.delta` or `session.reasoning.delta` events that share the same
/// non-empty `(sessionID, assistantMessageID)` and exact `(ordinal, partID)`, keeping `prev`'s
/// `hubAt` timestamp so `stream.paint` latency reflects the oldest unshown delta.
pub fn try_coalesce_delta(prev: &mut Incoming, next: &Incoming) -> bool {
    let (
        Incoming::Event { ty: prev_ty, data: prev_data },
        Incoming::Event { ty: next_ty, data: next_data },
    ) = (prev, next) else {
        return false;
    };
    if prev_ty != next_ty || !matches!(prev_ty.as_str(), "session.text.delta" | "session.reasoning.delta") {
        return false;
    }
    let (Some(pm), Some(nm)) = (prev_data.as_object_mut(), next_data.as_object()) else {
        return false;
    };
    let same_id = |k: &str| {
        pm.get(k).and_then(serde_json::Value::as_str).is_some_and(|s| !s.is_empty())
            && pm.get(k) == nm.get(k)
    };
    if !same_id("sessionID")
        || !same_id("assistantMessageID")
        || pm.get("ordinal") != nm.get("ordinal")
        || pm.get("partID") != nm.get("partID")
    {
        return false;
    }
    if let (Some(serde_json::Value::String(dst)), Some(serde_json::Value::String(src))) =
        (pm.get_mut("delta"), nm.get("delta"))
    {
        dst.push_str(src);
        return true;
    }
    false
}

fn stamp_heard(m: &mut Incoming, heard: u64) {
    if let Incoming::Event { data, .. } = m
        && let Some(map) = data.as_object_mut()
    {
        map.insert(HUB_AT.into(), heard.into());
    }
}

/// Non-blocking fan-out of one message across `subs`, moving ownership into the last subscriber
/// that wants `m` (so filtered tail subscribers like `express` do not force the main subscriber to clone).
fn deliver_one(subs: &mut Vec<Sub>, m: Incoming) -> (Wakes, Vec<Sub>) {
    let Some(mut last_want) = subs.iter().rposition(|s| s.wants(&m)) else {
        return (Wakes::None, Vec::new());
    };
    let mut wakes = Wakes::None;
    let mut dead = Vec::new();
    let mut i = 0;
    while i < last_want {
        match subs[i].send_one_cloned(&m) {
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
    match subs[last_want].send_one_owned(m) {
        SendOutcome::Sent => wakes.push(subs[last_want].wake.clone()),
        SendOutcome::Quiet => {}
        SendOutcome::Closed => dead.push(subs.remove(last_want)),
    }
    (wakes, dead)
}

/// Non-blocking fan-out of a batch across `subs`, moving ownership into the last subscriber that
/// matches at least one message in `batch`.
#[cfg(not(target_arch = "wasm32"))]
fn deliver_batch(subs: &mut Vec<Sub>, batch: Vec<Incoming>) -> (Wakes, Vec<Sub>) {
    let Some(mut last_want) = subs.iter().rposition(|s| batch.iter().any(|m| s.wants(m))) else {
        return (Wakes::None, Vec::new());
    };
    let mut wakes = Wakes::None;
    let mut dead = Vec::new();
    let mut i = 0;
    while i < last_want {
        match subs[i].send_cloned(&batch) {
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
    match subs[last_want].send_owned(batch) {
        SendOutcome::Sent => wakes.push(subs[last_want].wake.clone()),
        SendOutcome::Quiet => {}
        SendOutcome::Closed => dead.push(subs.remove(last_want)),
    }
    (wakes, dead)
}

/// Drains `inbox` into `subs` under the `fan` mutex; every subscriber channel is an unbounded
/// `mpsc::Sender`, so sending never blocks the SSE reader. Returned wakers and removed subscribers
/// are run and dropped only after the caller releases the lock.
#[cfg(not(target_arch = "wasm32"))]
fn flush_inbox(subs: &mut Vec<Sub>, inbox: &Receiver<Incoming>) -> (Wakes, Vec<Sub>) {
    let Ok(mut first) = inbox.try_recv() else {
        return (Wakes::None, Vec::new());
    };
    if subs.is_empty() {
        while inbox.try_recv().is_ok() {}
        return (Wakes::None, Vec::new());
    }
    let epoch = *EPOCH.get_or_init(Instant::now);
    let heard = epoch.elapsed().as_micros() as u64;
    stamp_heard(&mut first, heard);
    match inbox.try_recv() {
        Err(_) => deliver_one(subs, first),
        Ok(second) => {
            let mut batch = Vec::with_capacity(4);
            batch.push(first);
            for mut m in std::iter::once(second).chain(inbox.try_iter()) {
                if let Some(prev) = batch.last_mut()
                    && try_coalesce_delta(prev, &m)
                {
                    continue;
                }
                stamp_heard(&mut m, heard);
                batch.push(m);
            }
            deliver_batch(subs, batch)
        }
    }
}

/// Direct delivery hook invoked by `opencode-events` (and `opencode-verify`) after pushing onto
/// the hub's channel.
#[cfg(not(target_arch = "wasm32"))]
fn drain_fan(fan: &Mutex<Fan>) {
    let (wakes, dead) = {
        let mut guard = fan.lock().unwrap_or_else(|e| e.into_inner());
        let Fan::Open { subs, inbox } = &mut *guard else { return };
        flush_inbox(subs, inbox)
    };
    drop(dead);
    wakes.wake_all();
}

/// [`drain_fan`] for one message, on the web, where Rune drains the stream's channel.
#[cfg(target_arch = "wasm32")]
fn fan_one(mut m: Incoming, fan: &Mutex<Fan>) -> std::ops::ControlFlow<()> {
    let epoch = *EPOCH.get_or_init(Instant::now);
    stamp_heard(&mut m, epoch.elapsed().as_micros() as u64);
    let (wakes, dead) = {
        let mut guard = fan.lock().unwrap_or_else(|e| e.into_inner());
        let Fan::Open { subs } = &mut *guard else { return std::ops::ControlFlow::Break(()) };
        deliver_one(subs, m)
    };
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
