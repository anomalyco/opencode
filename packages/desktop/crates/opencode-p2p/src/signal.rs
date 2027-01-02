//! Non-blocking signaling and binary-relay WebSocket client with OS root trust (`net-trust`).
//!
//! TCP/TLS/WS dialing runs on a short-lived off-driver thread so a stalled or blackholed relay
//! never blocks healthy direct UDP connections or `open_stream` commands.

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use polling::{Event, Poller};
use serde_json::{Value, json};
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use crate::crypto::{
    Identity, build_auth_message, build_pair_publish_message, hex_decode_exact, hex_encode,
    verify_ed25519,
};
use crate::error::{CloseReason, P2pError, PairStatus};
use crate::ffi::Polled;

const RELAY_BIN_TAG: u8 = 0x01;
const RELAY_BIN_HDR_BYTES: usize = 33;
const MAX_RELAY_DATA_BYTES: usize = 65_536;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const MIN_BACKOFF_MS: u64 = 250;
const MAX_BACKOFF_MS: u64 = 30_000;
const DIALER_STACK_BYTES: usize = 512 * 1024;

pub(crate) type WsConn = WebSocket<MaybeTlsStream<TcpStream>>;

fn ws_tcp(ws: &WsConn) -> &TcpStream {
    match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::Rustls(s) => s.get_ref(),
        #[allow(unreachable_patterns)]
        _ => unreachable!(),
    }
}

fn ws_tls_wants_write(ws: &WsConn) -> bool {
    match ws.get_ref() {
        MaybeTlsStream::Plain(_) => false,
        MaybeTlsStream::Rustls(s) => s.conn.wants_write(),
        #[allow(unreachable_patterns)]
        _ => false,
    }
}

/// Verified `pair_found` rendezvous record from the signaling relay.
#[derive(Clone, Debug)]
pub(crate) struct PairFound {
    pub host_pub: [u8; 32],
    pub status: PairStatus,
}

/// Events emitted by [`SignalClient`] to the endpoint driver loop.
pub(crate) enum SignalEvent {
    StateChanged(bool),
    Offer { from_hex: String, sdp: String },
    Answer { from_hex: String, sdp: String },
    IceRestart { from_hex: String, sdp: String },
    Candidate { from_hex: String, candidate: String },
    Reject { from_hex: String, reason: CloseReason, protocol: Option<String> },
    RelayData { from_key: [u8; 32], payload: Vec<u8> },
}

/// Outbound JSON signaling message.
pub(crate) enum OutboundSignal<'a> {
    Offer { to: &'a str, sdp: &'a str, protocol: Option<&'a str> },
    Answer { to: &'a str, sdp: &'a str },
    IceRestart { to: &'a str, sdp: &'a str },
    Candidate { to: &'a str, candidate: &'a str },
}

struct PendingLookup {
    lookup_pub_hex: String,
    lookup_pub: [u8; 32],
    reply: Sender<Result<Option<PairFound>, P2pError>>,
}

/// Explicit lifecycle state of the signaling WebSocket connection.
enum SignalState {
    Disconnected { retry_at: Instant, attempt: u32 },
    Dialing { dial_gen: u64, rx: Receiver<Result<WsConn, String>>, attempt: u32 },
    AwaitingChallenge { deadline: Instant },
    AwaitingAuthed { deadline: Instant },
    Authed { next_ping_at: Instant },
    Fatal(String),
    Closed,
}

/// Non-blocking signaling WebSocket client driven by the endpoint's `polling::Poller` thread.
pub(crate) struct SignalClient {
    urls: Vec<String>,
    url_index: usize,
    identity: Identity,
    poll_key: usize,
    dial_gen: u64,
    state: SignalState,
    ws: Option<Polled<WsConn>>,
    tx_queue: VecDeque<Message>,
    wants_write: bool,
    /// Currently armed poller interest (`None` = disarmed after oneshot delivery,
    /// `Some(false)` = readable, `Some(true)` = readable + writable).
    armed: Option<bool>,
    ready_waiters: Vec<Sender<Result<(), P2pError>>>,
    pending_lookups: VecDeque<PendingLookup>,
}

impl SignalClient {
    pub(crate) fn new(urls: Vec<String>, identity: Identity, poll_key: usize) -> Self {
        Self {
            urls,
            url_index: 0,
            identity,
            poll_key,
            dial_gen: 0,
            state: SignalState::Disconnected { retry_at: Instant::now(), attempt: 0 },
            ws: None,
            tx_queue: VecDeque::new(),
            wants_write: false,
            armed: None,
            ready_waiters: Vec::new(),
            pending_lookups: VecDeque::new(),
        }
    }

    pub(crate) fn is_authed(&self) -> bool {
        matches!(self.state, SignalState::Authed { .. })
    }

    pub(crate) fn has_pending_writes(&self) -> bool {
        self.wants_write || !self.tx_queue.is_empty()
    }

    pub(crate) fn has_urls(&self) -> bool {
        !self.urls.is_empty()
    }

    pub(crate) fn is_fatal(&self) -> bool {
        matches!(self.state, SignalState::Fatal(_) | SignalState::Closed)
    }

    /// Merges newly requested relay URLs without duplicating entries; resets retry backoff when
    /// disconnected so newly added failover relays are tried promptly.
    pub(crate) fn add_relays(&mut self, relays: &[String]) {
        let mut added = false;
        for url in relays {
            let trimmed = url.trim();
            if !trimmed.is_empty() && !self.urls.iter().any(|u| u == trimmed) {
                self.urls.push(trimmed.to_owned());
                added = true;
            }
        }
        if added && let SignalState::Disconnected { retry_at, attempt } = &mut self.state {
            *retry_at = Instant::now();
            *attempt = 0;
        }
    }

    /// Marks the oneshot poller interest disarmed after `poller.wait` delivered `poll_key`.
    pub(crate) fn on_poll_event(&mut self) {
        self.armed = None;
    }

    pub(crate) fn wait_ready(&mut self, reply: Sender<Result<(), P2pError>>) {
        match &self.state {
            SignalState::Authed { .. } => {
                reply.send(Ok(())).ok();
            }
            SignalState::Fatal(msg) => {
                reply
                    .send(Err(P2pError::Signal { code: "fatal".into(), message: msg.clone() }))
                    .ok();
            }
            SignalState::Closed => {
                reply.send(Err(P2pError::ConnectFailed("signal client closed".into()))).ok();
            }
            _ if self.urls.is_empty() => {
                reply.send(Err(P2pError::ConnectFailed("no relay URLs configured".into()))).ok();
            }
            _ => self.ready_waiters.push(reply),
        }
    }

    pub(crate) fn send_signal(&mut self, msg: OutboundSignal<'_>) -> bool {
        if !self.is_authed() {
            return false;
        }
        let payload = match msg {
            OutboundSignal::Offer { to, sdp, protocol: Some(proto) } => {
                json!({ "type": "offer", "to": to, "sdp": sdp, "protocol": proto })
            }
            OutboundSignal::Offer { to, sdp, protocol: None } => {
                json!({ "type": "offer", "to": to, "sdp": sdp })
            }
            OutboundSignal::Answer { to, sdp } => {
                json!({ "type": "answer", "to": to, "sdp": sdp })
            }
            OutboundSignal::IceRestart { to, sdp } => {
                json!({ "type": "ice_restart", "to": to, "sdp": sdp })
            }
            OutboundSignal::Candidate { to, candidate } => {
                json!({ "type": "candidate", "to": to, "candidate": candidate })
            }
        };
        self.enqueue(Message::Text(payload.to_string().into()));
        true
    }

    pub(crate) fn send_relay(&mut self, dst_key: &[u8; 32], payload: &[u8]) -> bool {
        if !self.is_authed() || payload.len() > MAX_RELAY_DATA_BYTES {
            return false;
        }
        let mut frame = Vec::with_capacity(RELAY_BIN_HDR_BYTES + payload.len());
        frame.push(RELAY_BIN_TAG);
        frame.extend_from_slice(dst_key);
        frame.extend_from_slice(payload);
        self.enqueue(Message::Binary(frame.into()));
        true
    }

    pub(crate) fn send_pair_lookup(
        &mut self,
        lookup_pub: [u8; 32],
        reply: Sender<Result<Option<PairFound>, P2pError>>,
    ) {
        if !self.is_authed() {
            reply
                .send(Err(P2pError::Signal {
                    code: "not_authed".into(),
                    message: "relay signaling not authenticated".into(),
                }))
                .ok();
            return;
        }
        let lookup_pub_hex = hex_encode(&lookup_pub);
        let msg = json!({ "type": "pair_lookup", "lookup_pub_hex": lookup_pub_hex });
        self.pending_lookups.push_back(PendingLookup { lookup_pub_hex, lookup_pub, reply });
        self.enqueue(Message::Text(msg.to_string().into()));
    }

    fn enqueue(&mut self, msg: Message) {
        self.tx_queue.push_back(msg);
        self.wants_write = true;
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        match self.state {
            SignalState::Disconnected { retry_at, .. } if !self.urls.is_empty() => Some(retry_at),
            SignalState::AwaitingChallenge { deadline }
            | SignalState::AwaitingAuthed { deadline } => Some(deadline),
            SignalState::Authed { next_ping_at } => Some(next_ping_at),
            SignalState::Dialing { .. } | SignalState::Fatal(_) | SignalState::Closed => None,
            _ => None,
        }
    }

    /// Drives non-blocking dial handoffs, timers, outbound flushing, and inbound reads.
    pub(crate) fn poll(&mut self, poller: &Arc<Poller>, now: Instant) -> Vec<SignalEvent> {
        let mut events = Vec::new();
        match &self.state {
            SignalState::Closed | SignalState::Fatal(_) => return events,
            SignalState::Disconnected { retry_at, attempt } => {
                let (retry_at, attempt) = (*retry_at, *attempt);
                if !self.urls.is_empty() && now >= retry_at {
                    self.start_async_dial(poller, attempt, now);
                }
                return events;
            }
            SignalState::Dialing { .. } => {
                if !self.poll_dial_result(poller, now) {
                    return events;
                }
            }
            SignalState::AwaitingChallenge { deadline }
            | SignalState::AwaitingAuthed { deadline }
                if now >= *deadline =>
            {
                self.drop_ws_and_backoff(now, "signal auth timed out", &mut events);
                return events;
            }
            SignalState::Authed { next_ping_at } if now >= *next_ping_at => {
                self.enqueue(Message::Text(r#"{"type":"ping"}"#.into()));
                self.state = SignalState::Authed { next_ping_at: now + KEEPALIVE_INTERVAL };
            }
            _ => {}
        }

        self.flush_writes(now, &mut events);
        if self.ws.is_none() {
            return events;
        }
        self.drain_reads(now, &mut events);
        if self.ws.is_some() {
            self.flush_writes(now, &mut events);
            self.update_interest();
        }
        events
    }

    pub(crate) fn close(&mut self) {
        if matches!(self.state, SignalState::Closed) {
            return;
        }
        self.dial_gen = self.dial_gen.wrapping_add(1);
        self.state = SignalState::Closed;
        self.tx_queue.clear();
        self.wants_write = false;
        self.armed = None;
        if let Some(ws) = self.ws.take() {
            let mut raw = ws.remove(ws_tcp);
            raw.close(None).ok();
            raw.flush().ok();
        }
        for w in self.ready_waiters.drain(..) {
            w.send(Err(P2pError::ConnectFailed("signal client closed".into()))).ok();
        }
        for p in self.pending_lookups.drain(..) {
            p.reply
                .send(Err(P2pError::Signal {
                    code: "closed".into(),
                    message: "signal client closed".into(),
                }))
                .ok();
        }
    }

    fn start_async_dial(&mut self, poller: &Arc<Poller>, attempt: u32, now: Instant) {
        if self.urls.is_empty() {
            return;
        }
        let target = self.urls[self.url_index % self.urls.len()].clone();
        self.dial_gen = self.dial_gen.wrapping_add(1);
        let dial_gen = self.dial_gen;
        let (tx, rx) = channel();
        let wake_poller = Arc::clone(poller);
        let spawned = std::thread::Builder::new()
            .name("opencode-p2p-sig-dial".to_owned())
            .stack_size(DIALER_STACK_BYTES)
            .spawn(move || {
                let res = connect_ws(&target, CONNECT_TIMEOUT).map_err(|e| e.to_string());
                tx.send(res).ok();
                wake_poller.notify().ok();
            });
        if spawned.is_ok() {
            self.state = SignalState::Dialing { dial_gen, rx, attempt };
        } else {
            self.schedule_reconnect(attempt, now);
        }
    }

    /// Returns `true` if a fresh WebSocket attached and should be drained immediately.
    fn poll_dial_result(&mut self, poller: &Arc<Poller>, now: Instant) -> bool {
        let outcome = match &self.state {
            SignalState::Dialing { dial_gen, rx, attempt } => match rx.try_recv() {
                Ok(res) => Some((*dial_gen, *attempt, Some(res))),
                Err(TryRecvError::Disconnected) => Some((*dial_gen, *attempt, None)),
                Err(TryRecvError::Empty) => None,
            },
            _ => None,
        };
        let Some((dial_gen, attempt, maybe_res)) = outcome else {
            return false;
        };
        if dial_gen != self.dial_gen {
            return false;
        }
        match maybe_res {
            Some(Ok(ws)) => {
                let interest = Event::readable(self.poll_key);
                match Polled::add(Arc::clone(poller), ws, ws_tcp, interest) {
                    Ok(polled) => {
                        self.ws = Some(polled);
                        self.armed = Some(false);
                        self.wants_write = false;
                        self.tx_queue.clear();
                        self.state =
                            SignalState::AwaitingChallenge { deadline: now + CONNECT_TIMEOUT };
                        true
                    }
                    Err(_) => {
                        self.schedule_reconnect(attempt, now);
                        false
                    }
                }
            }
            Some(Err(_)) | None => {
                self.schedule_reconnect(attempt, now);
                false
            }
        }
    }

    fn schedule_reconnect(&mut self, attempt: u32, now: Instant) {
        let (next_attempt, delay) = if self.urls.len() > 1 {
            self.url_index = (self.url_index + 1) % self.urls.len();
            if self.url_index == 0 {
                (attempt.saturating_add(1), backoff_delay(attempt))
            } else {
                (attempt, Duration::ZERO)
            }
        } else {
            (attempt.saturating_add(1), backoff_delay(attempt))
        };
        self.state = SignalState::Disconnected { retry_at: now + delay, attempt: next_attempt };
    }

    fn drop_ws_and_backoff(&mut self, now: Instant, reason: &str, events: &mut Vec<SignalEvent>) {
        let was_authed = self.is_authed();
        if let Some(ws) = self.ws.take() {
            let _raw = ws.remove(ws_tcp);
        }
        self.tx_queue.clear();
        self.wants_write = false;
        self.armed = None;
        for p in self.pending_lookups.drain(..) {
            p.reply
                .send(Err(P2pError::Signal {
                    code: "disconnected".into(),
                    message: reason.to_owned(),
                }))
                .ok();
        }
        if was_authed {
            events.push(SignalEvent::StateChanged(false));
        }
        let attempt = match self.state {
            SignalState::Disconnected { attempt, .. } | SignalState::Dialing { attempt, .. } => {
                attempt
            }
            _ => 0,
        };
        self.schedule_reconnect(attempt, now);
    }

    fn fail_fatal(&mut self, code: &str, message: &str, events: &mut Vec<SignalEvent>) {
        let was_authed = self.is_authed();
        if let Some(ws) = self.ws.take() {
            let _raw = ws.remove(ws_tcp);
        }
        self.tx_queue.clear();
        self.wants_write = false;
        self.armed = None;
        self.dial_gen = self.dial_gen.wrapping_add(1);
        self.state = SignalState::Fatal(format!("{code}: {message}"));
        if was_authed {
            events.push(SignalEvent::StateChanged(false));
        }
        for w in self.ready_waiters.drain(..) {
            w.send(Err(P2pError::Signal { code: code.to_owned(), message: message.to_owned() }))
                .ok();
        }
        for p in self.pending_lookups.drain(..) {
            p.reply
                .send(Err(P2pError::Signal { code: code.to_owned(), message: message.to_owned() }))
                .ok();
        }
    }

    fn flush_writes(&mut self, now: Instant, events: &mut Vec<SignalEvent>) {
        let Some(ws) = self.ws.as_mut() else {
            return;
        };
        let raw = ws.get_mut();
        while let Some(msg) = self.tx_queue.pop_front() {
            match raw.write(msg) {
                Ok(()) => {}
                Err(tungstenite::Error::WriteBufferFull(back)) => {
                    self.tx_queue.push_front(*back);
                    self.wants_write = true;
                    break;
                }
                Err(tungstenite::Error::Io(ref e))
                    if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
                {
                    self.wants_write = true;
                    break;
                }
                Err(err) => {
                    self.drop_ws_and_backoff(now, &err.to_string(), events);
                    return;
                }
            }
        }
        match raw.flush() {
            Ok(()) => {
                self.wants_write = !self.tx_queue.is_empty() || ws_tls_wants_write(raw);
            }
            Err(tungstenite::Error::Io(ref e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                self.wants_write = true;
            }
            Err(err) => {
                self.drop_ws_and_backoff(now, &err.to_string(), events);
            }
        }
    }

    fn drain_reads(&mut self, now: Instant, events: &mut Vec<SignalEvent>) {
        for _ in 0..64 {
            let msg = {
                let Some(ws) = self.ws.as_mut() else { return };
                match ws.get_mut().read() {
                    Ok(m) => m,
                    Err(tungstenite::Error::Io(ref e)) if e.kind() == ErrorKind::WouldBlock => {
                        return;
                    }
                    Err(tungstenite::Error::Io(ref e)) if e.kind() == ErrorKind::Interrupted => {
                        continue;
                    }
                    Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                        self.drop_ws_and_backoff(now, "relay closed connection", events);
                        return;
                    }
                    Err(err) => {
                        self.drop_ws_and_backoff(now, &err.to_string(), events);
                        return;
                    }
                }
            };
            match msg {
                Message::Text(text) => self.handle_text(text.as_str(), now, events),
                Message::Binary(bytes) => {
                    if bytes.len() >= RELAY_BIN_HDR_BYTES
                        && bytes.len() <= RELAY_BIN_HDR_BYTES + MAX_RELAY_DATA_BYTES
                        && bytes[0] == RELAY_BIN_TAG
                    {
                        let mut from_key = [0u8; 32];
                        from_key.copy_from_slice(&bytes[1..RELAY_BIN_HDR_BYTES]);
                        events.push(SignalEvent::RelayData {
                            from_key,
                            payload: bytes[RELAY_BIN_HDR_BYTES..].to_vec(),
                        });
                    }
                }
                Message::Ping(_) => {
                    self.wants_write = true;
                }
                Message::Pong(_) | Message::Frame(_) => {}
                Message::Close(frame) => {
                    let reason = frame.as_ref().map(|f| f.reason.as_str()).unwrap_or("");
                    if reason == "duplicate_login" || reason == "auth_failed" {
                        self.fail_fatal(reason, "relay rejected authentication", events);
                    } else {
                        self.drop_ws_and_backoff(now, reason, events);
                    }
                    return;
                }
            }
            if self.ws.is_none() {
                return;
            }
        }
    }

    fn update_interest(&mut self) {
        let Some(ws) = self.ws.as_ref() else { return };
        let need_write = self.wants_write || ws_tls_wants_write(ws.get());
        if self.armed != Some(need_write) {
            let ev = if need_write {
                Event::all(self.poll_key)
            } else {
                Event::readable(self.poll_key)
            };
            if ws.modify(ws_tcp, ev).is_ok() {
                self.armed = Some(need_write);
            }
        }
    }

    fn handle_text(&mut self, raw: &str, now: Instant, events: &mut Vec<SignalEvent>) {
        let Ok(parsed) = serde_json::from_str::<Value>(raw) else { return };
        let Some(kind) = parsed["type"].as_str() else { return };
        match kind {
            "challenge" => {
                let Some(nonce_hex) = parsed["nonce_hex"].as_str() else { return };
                let Ok(nonce) = hex_decode_exact::<32>(nonce_hex) else { return };
                let preimage = build_auth_message(&nonce);
                let sig = self.identity.sign(&preimage);
                let auth = json!({
                    "type": "auth",
                    "peer_key_hex": self.identity.id_hex(),
                    "sig_hex": hex_encode(&sig),
                });
                self.enqueue(Message::Text(auth.to_string().into()));
                self.state = SignalState::AwaitingAuthed { deadline: now + CONNECT_TIMEOUT };
            }
            "authed" => {
                self.state = SignalState::Authed { next_ping_at: now + KEEPALIVE_INTERVAL };
                for w in self.ready_waiters.drain(..) {
                    w.send(Ok(())).ok();
                }
                events.push(SignalEvent::StateChanged(true));
            }
            "offer" => {
                if let (Some(from), Some(sdp)) = (parsed["from"].as_str(), parsed["sdp"].as_str()) {
                    events.push(SignalEvent::Offer {
                        from_hex: from.to_ascii_lowercase(),
                        sdp: sdp.to_owned(),
                    });
                }
            }
            "answer" => {
                if let (Some(from), Some(sdp)) = (parsed["from"].as_str(), parsed["sdp"].as_str()) {
                    events.push(SignalEvent::Answer {
                        from_hex: from.to_ascii_lowercase(),
                        sdp: sdp.to_owned(),
                    });
                }
            }
            "ice_restart" => {
                if let (Some(from), Some(sdp)) = (parsed["from"].as_str(), parsed["sdp"].as_str()) {
                    events.push(SignalEvent::IceRestart {
                        from_hex: from.to_ascii_lowercase(),
                        sdp: sdp.to_owned(),
                    });
                }
            }
            "candidate" => {
                if let (Some(from), Some(cand)) =
                    (parsed["from"].as_str(), parsed["candidate"].as_str())
                {
                    events.push(SignalEvent::Candidate {
                        from_hex: from.to_ascii_lowercase(),
                        candidate: cand.to_owned(),
                    });
                }
            }
            "reject" => {
                if let (Some(from), Some(reason_u64)) =
                    (parsed["from"].as_str(), parsed["reason"].as_u64())
                    && let Ok(code) = u8::try_from(reason_u64)
                {
                    let protocol = parsed["protocol"].as_str().map(str::to_owned);
                    events.push(SignalEvent::Reject {
                        from_hex: from.to_ascii_lowercase(),
                        reason: CloseReason::from_code(code),
                        protocol,
                    });
                }
            }
            "pair_found" => self.handle_pair_found(&parsed),
            "error" => {
                let code = parsed["code"].as_str().unwrap_or("unknown");
                let message = parsed["message"].as_str().unwrap_or("");
                if code == "auth_failed" || code == "duplicate_login" {
                    self.fail_fatal(code, message, events);
                    return;
                }
                if code == "not_found" {
                    if let Some(pending) = self.pending_lookups.pop_front() {
                        pending.reply.send(Ok(None)).ok();
                    }
                    return;
                }
                if matches!(code, "invalid_message" | "rate_limited")
                    && let Some(pending) = self.pending_lookups.pop_front()
                {
                    pending
                        .reply
                        .send(Err(P2pError::Signal {
                            code: code.to_owned(),
                            message: message.to_owned(),
                        }))
                        .ok();
                }
            }
            _ => {}
        }
    }

    fn handle_pair_found(&mut self, parsed: &Value) {
        let (Some(lp_hex), Some(pk_hex), Some(sig_hex), Some(seq), Some(status_str)) = (
            parsed["lookup_pub_hex"].as_str(),
            parsed["peer_key_hex"].as_str(),
            parsed["sig_hex"].as_str(),
            parsed["seq"].as_u64(),
            parsed["status"].as_str(),
        ) else {
            return;
        };
        let Some(status) = PairStatus::parse(status_str) else { return };
        let lp_lower = lp_hex.to_ascii_lowercase();
        let Some(pos) = self.pending_lookups.iter().position(|p| p.lookup_pub_hex == lp_lower)
        else {
            return;
        };
        let Some(pending) = self.pending_lookups.remove(pos) else { return };
        let (Ok(host_pub), Ok(sig)) =
            (hex_decode_exact::<32>(pk_hex), hex_decode_exact::<64>(sig_hex))
        else {
            pending
                .reply
                .send(Err(P2pError::Signal {
                    code: "invalid_format".into(),
                    message: "malformed pair_found hex".into(),
                }))
                .ok();
            return;
        };
        let preimage = build_pair_publish_message(seq, status, &host_pub);
        if !verify_ed25519(&pending.lookup_pub, &preimage, &sig) {
            pending
                .reply
                .send(Err(P2pError::Signal {
                    code: "invalid_signature".into(),
                    message: "pair_found signature verification failed".into(),
                }))
                .ok();
            return;
        }
        pending
            .reply
            .send(Ok(Some(PairFound { host_pub, status })))
            .ok();
    }
}

fn backoff_delay(attempt: u32) -> Duration {
    let shift = attempt.min(10);
    let cap = MIN_BACKOFF_MS.saturating_mul(1u64 << shift).min(MAX_BACKOFF_MS);
    let jitter = crate::crypto::random_bytes::<1>().map_or(128, |b| u64::from(b[0]));
    let ms = cap / 2 + (cap / 2).saturating_mul(jitter) / 255;
    Duration::from_millis(ms.max(MIN_BACKOFF_MS / 2))
}

fn connect_ws(url: &str, timeout: Duration) -> Result<WsConn, P2pError> {
    let req = url
        .into_client_request()
        .map_err(|e| P2pError::ConnectFailed(format!("invalid relay URL {url}: {e}")))?;
    let uri = req.uri();
    let tls = match uri.scheme_str() {
        Some(s) if s.eq_ignore_ascii_case("wss") => true,
        Some(s) if s.eq_ignore_ascii_case("ws") => false,
        _ => return Err(P2pError::ConnectFailed(format!("unsupported relay URL scheme in {url}"))),
    };
    let host = uri
        .host()
        .ok_or_else(|| P2pError::ConnectFailed(format!("missing host in relay URL {url}")))?;
    let host_bare = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host);
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let raw_addrs = (host_bare, port)
        .to_socket_addrs()
        .map_err(|e| P2pError::ConnectFailed(format!("DNS resolve failed for {host_bare}: {e}")))?;
    let addrs = net_trust::order_socket_addrs(raw_addrs);
    if addrs.is_empty() {
        return Err(P2pError::ConnectFailed(format!("no addresses resolved for {host_bare}")));
    }

    let deadline = Instant::now() + timeout;
    let mut dialed = None;
    let mut last_err = None;
    for (idx, addr) in addrs.iter().enumerate() {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        let left = (addrs.len() - idx).max(1) as u32;
        let slice = (rem / left).max(Duration::from_millis(500)).min(rem);
        match TcpStream::connect_timeout(addr, slice) {
            Ok(s) => {
                dialed = Some(s);
                break;
            }
            Err(err) => last_err = Some(err),
        }
    }
    let tcp = dialed.ok_or_else(|| {
        P2pError::ConnectFailed(match last_err {
            Some(err) => format!("relay TCP connect failed: {err}"),
            None => "relay TCP connect timed out".into(),
        })
    })?;
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return Err(P2pError::Timeout("relay TLS/WS handshake"));
    }
    tcp.set_nodelay(true).ok();
    tcp.set_read_timeout(Some(rem)).ok();
    tcp.set_write_timeout(Some(rem)).ok();

    let (ws, _) = tungstenite::client_tls_with_config(req, tcp, None, tls.then(net_trust::rustls_client_config).flatten().map(tungstenite::Connector::Rustls))
        .map_err(|e| P2pError::ConnectFailed(format!("relay WS handshake failed: {e}")))?;
    let sock = ws_tcp(&ws);
    sock.set_read_timeout(None).ok();
    sock.set_write_timeout(None).ok();
    sock.set_nonblocking(true)
        .map_err(|e| P2pError::ConnectFailed(format!("failed to set relay WS non-blocking: {e}")))?;
    Ok(ws)
}