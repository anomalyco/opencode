//! App-independent PsychoScript (JS) `WebSocket` service (`WebSocket.Connect`) with an explicit
//! lifecycle state machine, bounded outbound/inbound queues with byte-budget backpressure, TLS via
//! `net-trust`, and automatic teardown when the owning plugin half reloads or stops.

#![forbid(unsafe_code)]

mod connect;
mod machine;
#[cfg(not(target_arch = "wasm32"))]
mod native;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune_psychoscript::JsVal;

pub use self::connect::build;
pub use self::machine::{WsEffect, WsEvent, WsPayload, WsPhase, step};

/// Bounded queued inbound events per plugin half.
#[cfg(not(target_arch = "wasm32"))]
const MAX_INBOUND_EVENTS: usize = 1024;

/// Total inbound payload byte budget per plugin half (16 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_INBOUND_BYTES: usize = 16 << 20;

/// Per-socket inbound payload byte budget for fairness across sockets (8 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_SOCKET_INBOUND_BYTES: usize = 8 << 20;

/// Maximum WebSocket events delivered per poll so bursts do not stall a 120 Hz frame.
pub const MAX_DRAIN_PER_POLL: usize = 64;

pub(super) enum Inbound {
    Opened,
    Message { text: Option<String>, bytes: Option<Vec<u8>>, binary: bool },
    Closed { code: u16, reason: String },
    Error(String),
}

impl Inbound {
    fn byte_len(&self) -> usize {
        match self {
            Self::Message { text, bytes, .. } => {
                text.as_ref().map_or(0, String::len) + bytes.as_ref().map_or(0, Vec::len)
            }
            Self::Closed { reason, .. } => reason.len(),
            Self::Error(msg) => msg.len(),
            Self::Opened => 0,
        }
    }
}

#[derive(Default)]
pub(super) struct InboxState {
    queue: VecDeque<(u64, Inbound)>,
    total_bytes: usize,
    per_socket_bytes: HashMap<u64, usize>,
}

impl InboxState {
    #[cfg(not(target_arch = "wasm32"))]
    fn can_accept_message(&self, socket_id: u64, msg_bytes: usize) -> bool {
        if self.queue.len() >= MAX_INBOUND_EVENTS {
            return false;
        }
        let sock = self.per_socket_bytes.get(&socket_id).copied().unwrap_or(0);
        // Allow a single frame on an empty socket queue even if it exceeds the per-socket cap.
        if sock == 0 && self.total_bytes == 0 {
            return true;
        }
        self.total_bytes.saturating_add(msg_bytes) <= MAX_INBOUND_BYTES
            && sock.saturating_add(msg_bytes) <= MAX_SOCKET_INBOUND_BYTES
    }

    fn push(&mut self, socket_id: u64, item: Inbound) {
        let bytes = item.byte_len();
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        *self.per_socket_bytes.entry(socket_id).or_insert(0) += bytes;
        self.queue.push_back((socket_id, item));
    }

    fn subtract_bytes(&mut self, socket_id: u64, bytes: usize) {
        self.total_bytes = self.total_bytes.saturating_sub(bytes);
        if let Some(slot) = self.per_socket_bytes.get_mut(&socket_id) {
            *slot = slot.saturating_sub(bytes);
            if *slot == 0 {
                self.per_socket_bytes.remove(&socket_id);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Inbox {
    pub(super) state: Mutex<InboxState>,
    pub(super) has_pending: AtomicBool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) space_ready: std::sync::Condvar,
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) enum OutboundCmd {
    Text(String),
    Binary(Vec<u8>),
    Close { code: u16, reason: String },
    Abort,
}

#[derive(Clone)]
pub(super) struct Control {
    pub(super) phase: Arc<Mutex<WsPhase>>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) tx: std::sync::mpsc::SyncSender<OutboundCmd>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) pending_close: Arc<Mutex<Option<(u16, String)>>>,
    pub(super) inbox: Arc<Inbox>,
    pub(super) id: u64,
    pub(super) waker: Option<rune::Waker>,
}

impl Control {
    pub(super) fn state(&self) -> WsPhase {
        self.phase.lock().map(|g| *g).unwrap_or(WsPhase::Closed)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn send(&self, cmd: OutboundCmd) -> bool {
        if !matches!(self.state(), WsPhase::Connecting | WsPhase::Open) {
            return false;
        }
        self.tx.try_send(cmd).is_ok()
    }

    fn close(&self, code: u16, reason: String) {
        let effects = {
            let Ok(mut p) = self.phase.lock() else { return };
            step(&mut p, WsEvent::CloseRequested { code, reason })
        };
        for effect in effects {
            if let WsEffect::SendClose { code, reason } = effect {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let prev = self.pending_close.lock().ok().and_then(|mut slot| slot.replace((code, reason.clone())));
                    drop(prev);
                    self.tx.try_send(OutboundCmd::Close { code, reason }).ok();
                    self.inbox.space_ready.notify_all();
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = (code, reason);
                    self.apply_event(WsEvent::PeerClosed { code: 1000, reason: String::new() });
                }
            }
        }
    }

    fn abort(&self) {
        let effects = self.phase.lock().ok().map(|mut p| step(&mut p, WsEvent::Abort));
        drop(effects);
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.tx.try_send(OutboundCmd::Abort).ok();
            self.inbox.space_ready.notify_all();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn has_inbound_capacity(&self, next_bytes: usize) -> bool {
        self.inbox.state.lock().is_ok_and(|q| q.can_accept_message(self.id, next_bytes))
    }

    pub(super) fn apply_event(&self, event: WsEvent) {
        let mut effects = {
            let Ok(mut p) = self.phase.lock() else { return };
            step(&mut p, event)
        };
        if effects.is_empty() {
            return;
        }
        {
            let lock = self.inbox.state.lock();
            if let Ok(mut q) = lock {
                let mut pushed = false;
                for effect in effects.drain(..) {
                    let item = match effect {
                        WsEffect::EmitOpened => Inbound::Opened,
                        WsEffect::EmitMessage { text, bytes, binary } => Inbound::Message { text, bytes, binary },
                        WsEffect::EmitError(msg) => Inbound::Error(msg),
                        WsEffect::EmitClosed { code, reason } => Inbound::Closed { code, reason },
                        WsEffect::SendClose { .. } => continue,
                    };
                    q.push(self.id, item);
                    pushed = true;
                }
                if pushed {
                    self.inbox.has_pending.store(true, Ordering::Release);
                }
            }
        }
        drop(effects);
        if let Some(w) = &self.waker {
            w();
        }
    }
}

struct WsEntry {
    vm: u64,
    control: Control,
    opened: JsVal,
    message: JsVal,
    closed: JsVal,
    error: JsVal,
}

/// All live WebSockets belonging to one plugin half.
#[derive(Default)]
pub struct WebSockets {
    conns: RefCell<HashMap<u64, WsEntry>>,
    inbox: Arc<Inbox>,
}

impl Drop for WebSockets {
    fn drop(&mut self) {
        self.reap(None);
    }
}

impl WebSockets {
    /// Whether any WebSocket event is queued for draining (lock-free fast path).
    pub fn has_pending(&self) -> bool {
        self.inbox.has_pending.load(Ordering::Acquire)
    }

    /// Whether this half has any open or connecting WebSockets.
    pub fn is_busy(&self) -> bool {
        !self.conns.borrow().is_empty()
    }

    /// Drains up to [`MAX_DRAIN_PER_POLL`] queued WebSocket events for `vm`, returning
    /// `(deliveries, has_more)` so bursts spread smoothly across frames.
    pub fn drain(&self, vm: u64) -> (Vec<(JsVal, WsPayload)>, bool) {
        if !self.inbox.has_pending.load(Ordering::Acquire) {
            return (Vec::new(), false);
        }
        let mut popped = Vec::new();
        let (has_more, retired_queue, discarded) = {
            let Ok(mut q) = self.inbox.state.lock() else {
                return (Vec::new(), false);
            };
            if q.queue.is_empty() {
                self.inbox.has_pending.store(false, Ordering::Release);
                return (Vec::new(), false);
            }
            let mut kept = VecDeque::new();
            let mut discarded = Vec::new();
            let mut remaining_for_vm = false;
            let conns = self.conns.borrow();
            while let Some((id, ev)) = q.queue.pop_front() {
                let belongs = conns.get(&id).is_some_and(|e| e.vm == vm);
                if !belongs {
                    if conns.contains_key(&id) {
                        kept.push_back((id, ev));
                    } else {
                        let bytes = ev.byte_len();
                        q.subtract_bytes(id, bytes);
                        discarded.push(ev);
                    }
                    continue;
                }
                if popped.len() < MAX_DRAIN_PER_POLL {
                    let bytes = ev.byte_len();
                    q.subtract_bytes(id, bytes);
                    popped.push((id, ev));
                } else {
                    remaining_for_vm = true;
                    kept.push_back((id, ev));
                }
            }
            let old_queue = std::mem::replace(&mut q.queue, kept);
            self.inbox.has_pending.store(!q.queue.is_empty(), Ordering::Release);
            (remaining_for_vm, old_queue, discarded)
        };
        drop((retired_queue, discarded));
        #[cfg(not(target_arch = "wasm32"))]
        if !popped.is_empty() {
            self.inbox.space_ready.notify_all();
        }
        let mut out = Vec::with_capacity(popped.len());
        let mut conns = self.conns.borrow_mut();
        for (id, ev) in popped {
            let Some(entry) = conns.get(&id).filter(|e| e.vm == vm) else { continue };
            match ev {
                Inbound::Opened => out.push((entry.opened.clone(), WsPayload::Empty)),
                Inbound::Message { text, bytes, binary } => {
                    out.push((entry.message.clone(), WsPayload::Message { text, bytes, binary }));
                }
                Inbound::Error(message) => {
                    out.push((entry.error.clone(), WsPayload::Error { message }));
                }
                Inbound::Closed { code, reason } => {
                    out.push((entry.closed.clone(), WsPayload::Closed { code: i64::from(code), reason }));
                    conns.remove(&id);
                }
            }
        }
        (out, has_more)
    }

    /// Aborts and drops every WebSocket of this half whose VM is not `keep_vm`, and purges
    /// their buffered inbound events.
    pub fn reap(&self, keep_vm: Option<u64>) {
        let mut removed = Vec::new();
        self.conns.borrow_mut().retain(|&id, entry| {
            let keep = Some(entry.vm) == keep_vm;
            if !keep {
                entry.control.abort();
                removed.push(id);
            }
            keep
        });
        if !removed.is_empty() {
            let purged = self.inbox.state.lock().ok().map(|mut q| {
                let mut kept = VecDeque::with_capacity(q.queue.len());
                let mut discarded = Vec::new();
                while let Some((id, ev)) = q.queue.pop_front() {
                    if removed.contains(&id) {
                        let bytes = ev.byte_len();
                        q.subtract_bytes(id, bytes);
                        discarded.push(ev);
                    } else {
                        kept.push_back((id, ev));
                    }
                }
                let old_queue = std::mem::replace(&mut q.queue, kept);
                self.inbox.has_pending.store(!q.queue.is_empty(), Ordering::Release);
                (old_queue, discarded)
            });
            if let Some(retired) = purged {
                #[cfg(not(target_arch = "wasm32"))]
                self.inbox.space_ready.notify_all();
                drop(retired);
            }
        }
    }
}
