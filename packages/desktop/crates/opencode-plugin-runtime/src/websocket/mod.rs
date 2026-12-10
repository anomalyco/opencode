//! App-independent PsychoScript (JS) `WebSocket` service (`WebSocket.Connect`) with an explicit
//! lifecycle state machine, bounded outbound/inbound queues with byte-budget backpressure, TLS via
//! `net-trust`, and automatic teardown when the owning plugin half reloads or stops.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
mod native;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{JsError, JsFn, JsResult, JsVal};

use crate::bindings::{HostHandle, records::web_socket_handle as ws_keys, services::web_socket as binding};
use crate::js::{arg_opt_i64, arg_opt_str, arg_val, call_fn_val, method, record};

/// Bounded outbound frames per socket.
#[cfg(not(target_arch = "wasm32"))]
const MAX_OUTBOUND: usize = 256;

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

/// Explicit lifecycle phase of a plugin WebSocket connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WsPhase {
    Connecting,
    Open,
    Closing,
    Closed,
}

impl WsPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Open => "open",
            Self::Closing => "closing",
            Self::Closed => "closed",
        }
    }
}

/// Inputs driving [`step`].
#[derive(Debug)]
pub enum WsEvent {
    Connected,
    MessageText(String),
    MessageBinary(Vec<u8>),
    CloseRequested { code: u16, reason: String },
    PeerClosed { code: u16, reason: String },
    Failed(String),
    Abort,
}

/// Effects emitted by [`step`] for the caller to execute.
#[derive(Debug)]
pub enum WsEffect {
    EmitOpened,
    EmitMessage { text: Option<String>, bytes: Option<Vec<u8>>, binary: bool },
    EmitError(String),
    EmitClosed { code: u16, reason: String },
    SendClose { code: u16, reason: String },
}

/// Pure transition function for a WebSocket connection's explicit state machine.
pub fn step(phase: &mut WsPhase, event: WsEvent) -> Vec<WsEffect> {
    match (*phase, event) {
        (WsPhase::Connecting | WsPhase::Open | WsPhase::Closing, WsEvent::Abort) => {
            *phase = WsPhase::Closed;
            Vec::new()
        }
        (WsPhase::Connecting, WsEvent::Connected) => {
            *phase = WsPhase::Open;
            vec![WsEffect::EmitOpened]
        }
        (WsPhase::Connecting | WsPhase::Open, WsEvent::CloseRequested { code, reason }) => {
            *phase = WsPhase::Closing;
            vec![WsEffect::SendClose { code, reason }]
        }
        (WsPhase::Open, WsEvent::MessageText(text)) => {
            vec![WsEffect::EmitMessage { text: Some(text), bytes: None, binary: false }]
        }
        (WsPhase::Open, WsEvent::MessageBinary(bytes)) => {
            vec![WsEffect::EmitMessage { text: None, bytes: Some(bytes), binary: true }]
        }
        (WsPhase::Connecting | WsPhase::Open | WsPhase::Closing, WsEvent::PeerClosed { code, reason }) => {
            *phase = WsPhase::Closed;
            vec![WsEffect::EmitClosed { code, reason }]
        }
        (WsPhase::Connecting | WsPhase::Open | WsPhase::Closing, WsEvent::Failed(message)) => {
            *phase = WsPhase::Closed;
            vec![WsEffect::EmitError(message.clone()), WsEffect::EmitClosed { code: 1006, reason: message }]
        }
        _ => Vec::new(),
    }
}

/// Signal payload ready to marshal directly into JS (preserving native `Uint8Array` for binary frames).
pub enum WsPayload {
    Empty,
    Message { text: Option<String>, bytes: Option<Vec<u8>>, binary: bool },
    Closed { code: i64, reason: String },
    Error { message: String },
}

impl WsPayload {
    pub fn into_js_args(&self, ctx: &mut HostCtx<'_>) -> Vec<Val> {
        match self {
            Self::Empty => Vec::new(),
            Self::Message { text, bytes, binary } => vec![record(ctx, 3, |t| {
                t.bool("binary", *binary);
                t.opt_str("text", text.as_deref());
                if let Some(b) = bytes {
                    t.bytes("bytes", b);
                }
            })],
            Self::Closed { code, reason } => vec![record(ctx, 2, |t| {
                t.int("code", *code);
                t.str("reason", reason);
            })],
            Self::Error { message } => vec![record(ctx, 1, |t| {
                t.str("message", message);
            })],
        }
    }
}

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

static NEXT_WS: AtomicU64 = AtomicU64::new(1);

/// Validates an RFC 6455 close code (1000 or 3000..=4999) and reason byte length (<= 123).
fn validate_close(code: Option<i64>, reason: Option<String>) -> JsResult<(u16, String)> {
    let code = match code {
        None => 1000u16,
        Some(n) if n == 1000 || (3000..=4999).contains(&n) => n as u16,
        Some(n) => {
            return Err(JsError::runtime(format!(
                "WebSocketHandle.Close invalid status code {n} (expected 1000 or 3000-4999)"
            )));
        }
    };
    let reason = reason.unwrap_or_default();
    if reason.len() > 123 {
        return Err(JsError::runtime(
            "WebSocketHandle.Close reason exceeds 123 bytes (RFC 6455)",
        ));
    }
    Ok((code, reason))
}

struct WebSocketHost<F> {
    sockets: Rc<WebSockets>,
    get_vm: F,
    script_signal: JsFn,
    get_waker: fn() -> Option<rune::Waker>,
}

impl<F: Fn() -> u64 + 'static> binding::Service for WebSocketHost<F> {
    fn connect(
        &self,
        ctx: &mut HostCtx<'_>,
        url: String,
        opts: Option<spec::WsConnectOptions>,
    ) -> JsResult<HostHandle<spec::WebSocketHandle>> {
        connect(
            ctx,
            &self.sockets,
            (self.get_vm)(),
            &self.script_signal,
            self.get_waker,
            url,
            opts.unwrap_or_default(),
        )
        .map(HostHandle::new)
    }
}

/// Populates the `WebSocket` service object (`Connect`) for the given plugin `half`.
pub fn build(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    half: spec::Half,
    sockets: Rc<WebSockets>,
    get_vm: impl Fn() -> u64 + 'static,
    script_signal: JsFn,
    get_waker: fn() -> Option<rune::Waker>,
) -> JsResult<()> {
    binding::register(ctx, obj, half, Rc::new(WebSocketHost { sockets, get_vm, script_signal, get_waker }))
}

fn connect(
    ctx: &mut HostCtx<'_>,
    sockets: &Rc<WebSockets>,
    vm: u64,
    script_signal: &JsFn,
    get_waker: fn() -> Option<rune::Waker>,
    url: String,
    opts: spec::WsConnectOptions,
) -> JsResult<Val> {

    let sig_fn = script_signal.val(ctx);
    let opened_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let message_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let closed_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let error_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let opened = JsVal::pin(ctx, opened_val)
        .ok_or_else(|| JsError::runtime("WebSocket.Connect: failed to pin Opened signal"))?;
    let message = JsVal::pin(ctx, message_val)
        .ok_or_else(|| JsError::runtime("WebSocket.Connect: failed to pin Message signal"))?;
    let closed = JsVal::pin(ctx, closed_val)
        .ok_or_else(|| JsError::runtime("WebSocket.Connect: failed to pin Closed signal"))?;
    let error = JsVal::pin(ctx, error_val)
        .ok_or_else(|| JsError::runtime("WebSocket.Connect: failed to pin Error signal"))?;

    let id = NEXT_WS.fetch_add(1, Ordering::Relaxed);
    let phase = Arc::new(Mutex::new(WsPhase::Connecting));
    let waker = get_waker();

    #[cfg(not(target_arch = "wasm32"))]
    let (tx, rx) = std::sync::mpsc::sync_channel::<OutboundCmd>(MAX_OUTBOUND);

    let control = Control {
        phase,
        #[cfg(not(target_arch = "wasm32"))]
        tx,
        #[cfg(not(target_arch = "wasm32"))]
        pending_close: Arc::new(Mutex::new(None)),
        inbox: sockets.inbox.clone(),
        id,
        waker,
    };

    let h = ctx.new_object(7);
    ctx.obj_set(h, ws_keys::KEY_OPENED, opened_val);
    ctx.obj_set(h, ws_keys::KEY_MESSAGE, message_val);
    ctx.obj_set(h, ws_keys::KEY_CLOSED, closed_val);
    ctx.obj_set(h, ws_keys::KEY_ERROR, error_val);

    let c = control.clone();
    method(ctx, h, ws_keys::KEY_SEND.as_str(), move |ctx, args| {
        let data = arg_val(args, 0);
        if let Some(bytes) = ctx.as_bytes(data) {
            #[cfg(not(target_arch = "wasm32"))]
            {
                return Ok(Val::bool(c.send(OutboundCmd::Binary(bytes.to_vec()))));
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = (&c, bytes);
                return Ok(Val::bool(false));
            }
        }
        if let Some(text) = ctx.as_str(data) {
            #[cfg(not(target_arch = "wasm32"))]
            {
                return Ok(Val::bool(c.send(OutboundCmd::Text(text))));
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = (&c, text);
                return Ok(Val::bool(false));
            }
        }
        Err(JsError::type_error("WebSocketHandle.Send expects a string or Uint8Array"))
    });

    let c = control.clone();
    method(ctx, h, ws_keys::KEY_CLOSE.as_str(), move |ctx, args| {
        let code = arg_opt_i64(args, 0)?;
        let reason = arg_opt_str(ctx, args, 1)?;
        let (code, reason) = validate_close(code, reason)?;
        c.close(code, reason);
        Ok(Val::UNDEFINED)
    });

    let c = control.clone();
    method(ctx, h, ws_keys::KEY_STATE.as_str(), move |ctx, _| Ok(ctx.new_str(c.state().as_str())));

    // Register entry BEFORE spawning the worker so no thread can ever outlive or leak on error.
    sockets.conns.borrow_mut().insert(
        id,
        WsEntry {
            vm,
            control: control.clone(),
            opened,
            message,
            closed,
            error,
        },
    );

    #[cfg(not(target_arch = "wasm32"))]
    {
        let worker = control.clone();
        let headers = opts.headers.unwrap_or_default();
        let protocols = opts.protocols.unwrap_or_default();
        let spawned = std::thread::Builder::new()
            .name(format!("plugin-ws-{id}"))
            .spawn(move || native::run(worker, url, headers, protocols, rx));
        if let Err(e) = spawned {
            control.apply_event(WsEvent::Failed(format!("failed to start WebSocket worker: {e}")));
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (url, opts);
        control.apply_event(WsEvent::Failed("WebSocket service is not available on wasm32".into()));
    }

    Ok(h)
}
