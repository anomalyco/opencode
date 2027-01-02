//! Thin non-blocking WebSocket table keyed by `bp_ep_*`'s generation-stamped `relay_idx`.
//!
//! All signaling JSON, authentication, keepalives, backoff, and relay framing live inside
//! `libblood_p2p`. TCP/TLS/WS dialing runs on a short-lived off-driver thread so a stalled relay
//! never blocks healthy direct UDP connections or stream commands.

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use polling::{Event, Poller};
use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use crate::ffi::Polled;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DIALER_STACK_BYTES: usize = 512 * 1024;
const FIRST_POLL_KEY: usize = 16;
const MAX_READS_PER_POLL: usize = 64;

type WsConn = WebSocket<MaybeTlsStream<TcpStream>>;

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

pub(crate) enum WsEvent {
    Open(u32),
    Text(u32, String),
    Bin(u32, Vec<u8>),
    Closed { relay_idx: u32, code: u16, reason: String },
}

enum WsSlot {
    Dialing {
        rx: Receiver<Result<WsConn, String>>,
        queued: VecDeque<Message>,
    },
    Open {
        ws: Box<Polled<WsConn>>,
        poll_key: usize,
        tx: VecDeque<Message>,
        needs_flush: bool,
    },
}

pub(crate) struct WsTable {
    slots: HashMap<u32, WsSlot>,
    by_poll_key: HashMap<usize, u32>,
    next_poll_key: usize,
    unflushed_enqueue: bool,
}

impl WsTable {
    pub(crate) fn new() -> Self {
        Self {
            slots: HashMap::new(),
            by_poll_key: HashMap::new(),
            next_poll_key: FIRST_POLL_KEY,
            unflushed_enqueue: false,
        }
    }

    /// True if an outbound frame was queued on an open socket since the last [`Self::poll`].
    pub(crate) fn has_unflushed_enqueue(&self) -> bool {
        self.unflushed_enqueue
    }

    fn alloc_poll_key(&mut self) -> usize {
        loop {
            let key = self.next_poll_key;
            self.next_poll_key = key.wrapping_add(1).max(FIRST_POLL_KEY);
            if !self.by_poll_key.contains_key(&key) {
                return key;
            }
        }
    }

    pub(crate) fn connect(&mut self, relay_idx: u32, url: &str, poller: &Arc<Poller>) {
        self.remove_slot(relay_idx, None);
        let (tx, rx) = channel();
        let url_owned = url.to_owned();
        let wake = Arc::clone(poller);
        let spawned = std::thread::Builder::new()
            .name("opencode-p2p-ws-dial".to_owned())
            .stack_size(DIALER_STACK_BYTES)
            .spawn(move || {
                let res = connect_ws(&url_owned, CONNECT_TIMEOUT);
                tx.send(res).ok();
                wake.notify().ok();
            });
        if let Err(err) = spawned {
            let (err_tx, err_rx) = channel();
            err_tx.send(Err(format!("failed to spawn relay dialer: {err}"))).ok();
            self.slots.insert(relay_idx, WsSlot::Dialing { rx: err_rx, queued: VecDeque::new() });
            poller.notify().ok();
            return;
        }
        self.slots.insert(relay_idx, WsSlot::Dialing { rx, queued: VecDeque::new() });
    }

    pub(crate) fn send_text(&mut self, relay_idx: u32, text: &str) {
        self.enqueue(relay_idx, Message::Text(text.to_owned().into()));
    }

    pub(crate) fn send_bin(&mut self, relay_idx: u32, data: &[u8]) {
        self.enqueue(relay_idx, Message::Binary(data.to_vec().into()));
    }

    fn enqueue(&mut self, relay_idx: u32, msg: Message) {
        match self.slots.get_mut(&relay_idx) {
            Some(WsSlot::Dialing { queued, .. }) => queued.push_back(msg),
            Some(WsSlot::Open { tx, .. }) => {
                tx.push_back(msg);
                self.unflushed_enqueue = true;
            }
            None => {}
        }
    }

    pub(crate) fn close(&mut self, relay_idx: u32, code: u16) {
        self.remove_slot(relay_idx, Some(code));
    }

    pub(crate) fn close_all(&mut self) {
        let ids: Vec<u32> = self.slots.keys().copied().collect();
        for id in ids {
            self.remove_slot(id, Some(1000));
        }
    }

    fn remove_slot(&mut self, relay_idx: u32, close_code: Option<u16>) {
        if let Some(WsSlot::Open { ws, poll_key, .. }) = self.slots.remove(&relay_idx) {
            self.by_poll_key.remove(&poll_key);
            let mut raw = ws.remove(ws_tcp);
            if let Some(code) = close_code.filter(|&c| c != 0) {
                let frame = CloseFrame { code: CloseCode::from(code), reason: "".into() };
                raw.close(Some(frame)).ok();
                raw.flush().ok();
            }
        }
    }

    pub(crate) fn on_poll_event(&self, key: usize) {
        let Some(&relay_idx) = self.by_poll_key.get(&key) else { return };
        if let Some(WsSlot::Open { ws, poll_key, tx, needs_flush }) = self.slots.get(&relay_idx) {
            let want_write = *needs_flush || !tx.is_empty() || ws_tls_wants_write(ws.get());
            let interest = if want_write { Event::all(*poll_key) } else { Event::readable(*poll_key) };
            ws.modify(ws_tcp, interest).ok();
        }
    }

    /// Completes pending dials, flushes outbound queues, reads inbound frames, and re-arms poller
    /// interest for every active relay WebSocket. Returns `true` when any open socket hit
    /// [`MAX_READS_PER_POLL`] and may still hold buffered inbound frames.
    pub(crate) fn poll(&mut self, poller: &Arc<Poller>, out: &mut Vec<WsEvent>) -> bool {
        self.unflushed_enqueue = false;
        let mut more_reads = false;
        let ids: Vec<u32> = self.slots.keys().copied().collect();
        for relay_idx in ids {
            let Some(slot) = self.slots.remove(&relay_idx) else { continue };
            match slot {
                WsSlot::Dialing { rx, queued } => match rx.try_recv() {
                    Ok(Ok(conn)) => {
                        let poll_key = self.alloc_poll_key();
                        let interest = if queued.is_empty() {
                            Event::readable(poll_key)
                        } else {
                            Event::all(poll_key)
                        };
                        match Polled::add(Arc::clone(poller), conn, ws_tcp, interest) {
                            Ok(ws) => {
                                self.by_poll_key.insert(poll_key, relay_idx);
                                out.push(WsEvent::Open(relay_idx));
                                more_reads |= self.drive_open(
                                    relay_idx,
                                    Box::new(ws),
                                    poll_key,
                                    queued,
                                    false,
                                    out,
                                );
                            }
                            Err(err) => out.push(WsEvent::Closed {
                                relay_idx,
                                code: 1006,
                                reason: err.to_string(),
                            }),
                        }
                    }
                    Ok(Err(reason)) => {
                        out.push(WsEvent::Closed { relay_idx, code: 1006, reason });
                    }
                    Err(TryRecvError::Empty) => {
                        self.slots.insert(relay_idx, WsSlot::Dialing { rx, queued });
                    }
                    Err(TryRecvError::Disconnected) => {
                        out.push(WsEvent::Closed {
                            relay_idx,
                            code: 1006,
                            reason: "relay dialer exited".into(),
                        });
                    }
                },
                WsSlot::Open { ws, poll_key, tx, needs_flush } => {
                    more_reads |= self.drive_open(relay_idx, ws, poll_key, tx, needs_flush, out);
                }
            }
        }
        more_reads
    }

    fn drive_open(
        &mut self,
        relay_idx: u32,
        mut ws: Box<Polled<WsConn>>,
        poll_key: usize,
        mut tx: VecDeque<Message>,
        mut needs_flush: bool,
        out: &mut Vec<WsEvent>,
    ) -> bool {
        let mut closed: Option<(u16, String)> = None;

        // 1. Flush queued outbound frames.
        if let Err(err) = flush_ws(ws.get_mut(), &mut tx, &mut needs_flush) {
            closed = Some(err);
        }

        // 2. Read bounded inbound frames.
        let mut drained = false;
        if closed.is_none() {
            for _ in 0..MAX_READS_PER_POLL {
                match ws.get_mut().read() {
                    Ok(Message::Text(text)) => {
                        out.push(WsEvent::Text(relay_idx, text.as_str().to_owned()));
                    }
                    Ok(Message::Binary(bin)) => {
                        out.push(WsEvent::Bin(relay_idx, bin.to_vec()));
                    }
                    Ok(Message::Ping(_) | Message::Pong(_)) => {
                        needs_flush = true;
                    }
                    Ok(Message::Close(frame)) => {
                        let (code, reason) = match frame {
                            Some(f) => (u16::from(f.code), f.reason.as_str().to_owned()),
                            None => (1000, String::new()),
                        };
                        closed = Some((code, reason));
                        break;
                    }
                    Ok(Message::Frame(_)) => {}
                    Err(tungstenite::Error::Io(err)) if err.kind() == ErrorKind::Interrupted => {
                        continue;
                    }
                    Err(tungstenite::Error::Io(err)) if err.kind() == ErrorKind::WouldBlock => {
                        drained = true;
                        break;
                    }
                    Err(
                        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed,
                    ) => {
                        closed = Some((1000, String::new()));
                        break;
                    }
                    Err(err) => {
                        closed = Some((1006, err.to_string()));
                        break;
                    }
                }
            }
        }

        // 3. Flush any automatic Pong replies queued during reads.
        if closed.is_none()
            && needs_flush
            && let Err(err) = flush_ws(ws.get_mut(), &mut tx, &mut needs_flush)
        {
            closed = Some(err);
        }

        if let Some((code, reason)) = closed {
            self.by_poll_key.remove(&poll_key);
            let _ = ws.remove(ws_tcp);
            out.push(WsEvent::Closed { relay_idx, code, reason });
            return false;
        }

        let want_write = needs_flush || !tx.is_empty() || ws_tls_wants_write(ws.get());
        let interest = if want_write { Event::all(poll_key) } else { Event::readable(poll_key) };
        ws.modify(ws_tcp, interest).ok();
        self.slots.insert(relay_idx, WsSlot::Open { ws, poll_key, tx, needs_flush });
        !drained
    }
}

/// Flushes `ws`'s internal output buffer while `*needs_flush` is set. Returns `Ok(false)` on
/// `WouldBlock` and retries `Interrupted` in place.
fn flush_ws_once(ws: &mut WsConn, needs_flush: &mut bool) -> Result<bool, (u16, String)> {
    while *needs_flush {
        match ws.flush() {
            Ok(()) => *needs_flush = false,
            Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::Interrupted => continue,
            Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => return Ok(false),
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return Err((1000, String::new()));
            }
            Err(e) => return Err((1006, e.to_string())),
        }
    }
    Ok(true)
}

fn flush_ws(
    ws: &mut WsConn,
    tx: &mut VecDeque<Message>,
    needs_flush: &mut bool,
) -> Result<(), (u16, String)> {
    if !flush_ws_once(ws, needs_flush)? {
        return Ok(());
    }
    while !tx.is_empty() {
        let before = tx.len();
        while let Some(msg) = tx.pop_front() {
            match ws.write(msg) {
                Ok(()) => *needs_flush = true,
                Err(tungstenite::Error::WriteBufferFull(back)) => {
                    tx.push_front(*back);
                    *needs_flush = true;
                    break;
                }
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
                {
                    // `tungstenite` appends the frame to `out_buffer` before writing to the stream.
                    *needs_flush = true;
                    if e.kind() == ErrorKind::WouldBlock {
                        return Ok(());
                    }
                    break;
                }
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                    return Err((1000, String::new()));
                }
                Err(e) => return Err((1006, e.to_string())),
            }
        }
        if !flush_ws_once(ws, needs_flush)? {
            return Ok(());
        }
        if tx.len() == before {
            return Err((1006, "websocket write buffer full".into()));
        }
    }
    Ok(())
}

fn connect_ws(url: &str, timeout: Duration) -> Result<WsConn, String> {
    let req = url
        .into_client_request()
        .map_err(|e| format!("invalid relay URL {url}: {e}"))?;
    let uri = req.uri();
    let tls = match uri.scheme_str() {
        Some(s) if s.eq_ignore_ascii_case("wss") => true,
        Some(s) if s.eq_ignore_ascii_case("ws") => false,
        _ => return Err(format!("unsupported relay URL scheme in {url}")),
    };
    let host = uri.host().ok_or_else(|| format!("missing host in relay URL {url}"))?;
    let host_bare = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host);
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let raw_addrs = (host_bare, port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolve failed for {host_bare}: {e}"))?;
    let addrs = net_trust::order_socket_addrs(raw_addrs);
    if addrs.is_empty() {
        return Err(format!("no addresses resolved for {host_bare}"));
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
    let tcp = dialed.ok_or_else(|| match last_err {
        Some(err) => format!("relay TCP connect failed: {err}"),
        None => "relay TCP connect timed out".into(),
    })?;
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return Err("relay TLS/WS handshake timed out".into());
    }
    tcp.set_nodelay(true).ok();
    tcp.set_read_timeout(Some(rem)).ok();
    tcp.set_write_timeout(Some(rem)).ok();

    let (ws, _) = tungstenite::client_tls_with_config(req, tcp, None, tls.then(net_trust::rustls_client_config).flatten().map(tungstenite::Connector::Rustls))
        .map_err(|e| format!("relay WS handshake failed: {e}"))?;
    let sock = ws_tcp(&ws);
    sock.set_read_timeout(None).ok();
    sock.set_write_timeout(None).ok();
    sock.set_nonblocking(true)
        .map_err(|e| format!("failed to set relay WS non-blocking: {e}"))?;
    Ok(ws)
}