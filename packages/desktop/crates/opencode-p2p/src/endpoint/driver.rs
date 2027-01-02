//! Dedicated `polling::Poller` host loop pumping UDP, relay WebSockets, timers, and `bp_ep_*`.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, UdpSocket};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use polling::{Event, Events, Poller};
use socket2::{Domain, Protocol, Socket, Type};

use super::{ConnLifetime, DriverCmd, EndpointInner, P2pConn, PairReply, now_mono_ns, now_unix_secs};
use crate::codec::{
    decode_path_info, encode_conn_config, encode_ep_config, encode_relay_urls,
    encode_sockaddr_stack, push_sockaddr,
};
use crate::crypto::{Identity, random_bytes};
use crate::error::{CloseReason, P2pError};
use crate::ffi::{
    BP_EP_ALREADY_CONNECTED, BP_ERR_CLOSED, BP_ERR_INVALID_FORMAT, BP_NO_DEADLINE, BP_OK,
    BloodP2pLib, Polled, wipe_bytes,
};
use crate::net;
use crate::stream::{P2pStream, StreamShared};
use crate::ws::{WsEvent, WsTable};

const KEY_UDP4: usize = 1;
const KEY_UDP6: usize = 2;
const DEFAULT_RX_HIGH_WATER_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ENDPOINT_CONNS: u32 = 64;
const MAX_UDP_READS_PER_TICK: usize = 128;

pub(super) enum RelayPhase {
    Waiting,
    Authed,
    Fatal { code: &'static str, message: String },
}

pub(super) type DialReply = Sender<Result<P2pConn, P2pError>>;

pub(super) struct ActiveConn {
    conn_id: u64,
    pub(super) peer_id: [u8; 32],
    protocol: String,
    pub(super) connected: bool,
    closed: Arc<AtomicBool>,
    close_info: Arc<Mutex<Option<(CloseReason, bool)>>>,
    active_streams: Arc<AtomicUsize>,
    pub(super) pending_life: Option<Arc<ConnLifetime>>,
    pub(super) life_weak: Weak<ConnLifetime>,
    pub(super) waiters: Vec<(u64, DialReply)>,
    pub(super) streams: HashMap<u16, Arc<StreamShared>>,
}

impl ActiveConn {
    pub(super) fn make_handle(&self, life: Arc<ConnLifetime>) -> P2pConn {
        P2pConn {
            conn_id: self.conn_id,
            peer_id: self.peer_id,
            closed: Arc::clone(&self.closed),
            close_info: Arc::clone(&self.close_info),
            active_streams: Arc::clone(&self.active_streams),
            life,
        }
    }
}

pub(super) struct PendingPair {
    pub(super) req_id: u64,
    pub(super) reply: PairReply,
}

pub(super) struct Driver {
    pub(super) lib: Arc<BloodP2pLib>,
    pub(super) ep: u64,
    pub(super) poller: Arc<Poller>,
    cmd_tx: Sender<DriverCmd>,
    pub(super) udp4: Option<Polled<UdpSocket>>,
    pub(super) udp6: Option<Polled<UdpSocket>>,
    local_addrs_buf: Vec<u8>,
    relays: Vec<String>,
    pub(super) ws: WsTable,
    ws_events: Vec<WsEvent>,
    pub(super) relay_phase: RelayPhase,
    pub(super) ready_waiters: Vec<Sender<Result<(), P2pError>>>,
    pub(super) unusable: Arc<AtomicBool>,
    pub(super) conns: HashMap<u64, ActiveConn>,
    pub(super) pairs: HashMap<u64, PendingPair>,
    pub(super) pair_by_req: HashMap<u64, u64>,
    pub(super) poll_buf: Vec<u8>,
    rx_udp_buf: Vec<u8>,
}

fn bind_udp4() -> Result<(UdpSocket, u16), P2pError> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    sock.set_nonblocking(true)?;
    let port = sock.local_addr()?.port();
    Ok((sock, port))
}

fn bind_udp6() -> Option<(UdpSocket, u16)> {
    let sock = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP)).ok()?;
    sock.set_only_v6(true).ok()?;
    sock.set_nonblocking(true).ok()?;
    let addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0);
    sock.bind(&addr.into()).ok()?;
    let udp: UdpSocket = sock.into();
    let port = udp.local_addr().ok()?.port();
    Some((udp, port))
}

fn encode_local_addrs(udp4_port: u16, udp6_port: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    if udp4_port > 0 {
        for ip in net::discover_local_v4() {
            push_sockaddr(&mut out, SocketAddr::V4(SocketAddrV4::new(ip, udp4_port)));
        }
    }
    if udp6_port > 0 {
        for ip in net::discover_local_v6() {
            push_sockaddr(&mut out, SocketAddr::V6(SocketAddrV6::new(ip, udp6_port, 0, 0)));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_driver(
    lib: Arc<BloodP2pLib>,
    mut client_seed: [u8; 32],
    relays: Vec<String>,
    stun_addr: Option<String>,
    poller: Arc<Poller>,
    cmd_tx: Sender<DriverCmd>,
    cmd_rx: Receiver<DriverCmd>,
    boot_tx: Sender<Result<Identity, P2pError>>,
    stopped: Arc<AtomicBool>,
    unusable: Arc<AtomicBool>,
) {
    struct StopGuard(Arc<AtomicBool>);
    impl Drop for StopGuard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let stop_guard = StopGuard(stopped);
    let mut rand_seed = match random_bytes::<32>() {
        Ok(b) => b,
        Err(err) => {
            wipe_bytes(&mut client_seed);
            boot_tx.send(Err(err)).ok();
            return;
        }
    };
    let now_ns = now_mono_ns();
    let cfg_tlv = encode_ep_config(MAX_ENDPOINT_CONNS);
    let ep_res = lib.ep_new(&client_seed, &rand_seed, &cfg_tlv, now_unix_secs(), now_ns);
    wipe_bytes(&mut client_seed);
    wipe_bytes(&mut rand_seed);
    let ep = match ep_res {
        Ok(h) => h,
        Err(err) => {
            boot_tx.send(Err(err)).ok();
            return;
        }
    };

    let identity = match lib.ep_identity(ep) {
        Ok(id) => id,
        Err(err) => {
            lib.ep_free(ep);
            boot_tx.send(Err(err)).ok();
            return;
        }
    };

    let (udp4, udp4_port, udp4_err) = match bind_udp4() {
        Ok((s, port)) => {
            match Polled::add(Arc::clone(&poller), s, |u| u, Event::readable(KEY_UDP4)) {
                Ok(p) => (Some(p), port, None),
                Err(err) => (None, 0, Some(P2pError::Io(err))),
            }
        }
        Err(err) => (None, 0, Some(err)),
    };
    let (udp6, udp6_port) = match bind_udp6() {
        Some((s, port)) => {
            match Polled::add(Arc::clone(&poller), s, |u| u, Event::readable(KEY_UDP6)) {
                Ok(p) => (Some(p), port),
                Err(_) => (None, 0),
            }
        }
        None => (None, 0),
    };
    if udp4.is_none()
        && udp6.is_none()
        && relays.is_empty()
        && let Some(err) = udp4_err
    {
        lib.ep_free(ep);
        boot_tx.send(Err(err)).ok();
        return;
    }

    let local_addrs_buf = encode_local_addrs(udp4_port, udp6_port);
    lib.ep_set_local_addrs(ep, &local_addrs_buf, &[], now_ns);

    if !relays.is_empty() {
        let encoded = match encode_relay_urls(&relays) {
            Ok(b) => b,
            Err(err) => {
                if let Some(u4) = udp4 {
                    let _ = u4.remove(|s| s);
                }
                if let Some(u6) = udp6 {
                    let _ = u6.remove(|s| s);
                }
                lib.ep_free(ep);
                boot_tx.send(Err(err)).ok();
                return;
            }
        };
        let rc = lib.ep_set_relays(ep, &encoded, now_ns);
        if rc != BP_OK {
            if let Some(u4) = udp4 {
                let _ = u4.remove(|s| s);
            }
            if let Some(u6) = udp6 {
                let _ = u6.remove(|s| s);
            }
            lib.ep_free(ep);
            boot_tx
                .send(Err(P2pError::InvalidArgument(format!("bp_ep_set_relays failed (code {rc})"))))
                .ok();
            return;
        }
    }

    let mut driver = Driver {
        lib,
        ep,
        poller: Arc::clone(&poller),
        cmd_tx: cmd_tx.clone(),
        udp4,
        udp6,
        local_addrs_buf,
        relays,
        ws: WsTable::new(),
        ws_events: Vec::with_capacity(16),
        relay_phase: RelayPhase::Waiting,
        ready_waiters: Vec::new(),
        unusable,
        conns: HashMap::new(),
        pairs: HashMap::new(),
        pair_by_req: HashMap::new(),
        poll_buf: vec![0u8; 256 * 1024],
        rx_udp_buf: vec![0u8; 65_536],
    };

    boot_tx.send(Ok(identity)).ok();

    if let Some(addr) = stun_addr.filter(|_| driver.udp4.is_some()) {
        std::thread::Builder::new()
            .name("opencode-p2p-stun".to_owned())
            .spawn(move || {
                if let Some(target) = net::resolve_stun_v4(&addr)
                    && cmd_tx.send(DriverCmd::StunResolved { target }).is_ok()
                {
                    poller.notify().ok();
                }
            })
            .ok();
    }

    let done = driver.run_loop(cmd_rx);
    driver.shutdown_all();
    drop(stop_guard);
    if let Some(tx) = done {
        tx.send(()).ok();
    }
}

impl Driver {
    fn run_loop(&mut self, cmd_rx: Receiver<DriverCmd>) -> Option<Sender<()>> {
        let mut events = Events::with_capacity(NonZeroUsize::MIN.saturating_add(15));
        loop {
            let mut stop_done = None;
            let mut should_stop = false;
            while let Ok(cmd) = cmd_rx.try_recv() {
                if let DriverCmd::Shutdown { done } = cmd {
                    stop_done = done;
                    should_stop = true;
                    break;
                }
                self.handle_cmd(cmd);
            }
            if should_stop {
                return stop_done;
            }

            self.drain_udp();
            self.pump_ws();

            let now_ns = now_mono_ns();
            let dl = self.lib.ep_next_deadline_ns(self.ep);
            if dl <= now_ns {
                self.lib.ep_tick(self.ep, now_ns);
            }

            self.flush_all_tx();
            self.drain_ep();
            // Flush outbound WS actions just emitted by `bp_ep_poll` (and any immediate replies).
            let mut ws_more = false;
            for _ in 0..4 {
                let (had_events, more_reads) = self.pump_ws();
                ws_more = more_reads;
                if !had_events {
                    break;
                }
                self.drain_ep();
            }

            // Never sleep in `poller.wait` while inbound WS frames remain buffered after hitting
            // `MAX_READS_PER_POLL` or outbound frames were queued during the final `drain_ep()`.
            let timeout = if ws_more || self.ws.has_unflushed_enqueue() {
                Some(Duration::ZERO)
            } else {
                self.compute_wait_timeout()
            };
            events.clear();
            match self.poller.wait(&mut events, timeout) {
                Ok(_) => {
                    for ev in events.iter() {
                        match ev.key {
                            KEY_UDP4 => {
                                if let Some(u4) = &self.udp4 {
                                    u4.modify(|s| s, Event::readable(KEY_UDP4)).ok();
                                }
                            }
                            KEY_UDP6 => {
                                if let Some(u6) = &self.udp6 {
                                    u6.modify(|s| s, Event::readable(KEY_UDP6)).ok();
                                }
                            }
                            key => self.ws.on_poll_event(key),
                        }
                    }
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }

    fn handle_cmd(&mut self, cmd: DriverCmd) {
        let now_ns = now_mono_ns();
        match cmd {
            DriverCmd::AddRelays { relays } => {
                let mut merged = self.relays.clone();
                for url in relays {
                    let trimmed = url.trim();
                    if !trimmed.is_empty() && !merged.iter().any(|u| u == trimmed) {
                        merged.push(trimmed.to_owned());
                    }
                }
                if merged.len() != self.relays.len()
                    && let Ok(encoded) = encode_relay_urls(&merged)
                    && self.lib.ep_set_relays(self.ep, &encoded, now_ns) == BP_OK
                {
                    self.relays = merged;
                }
            }
            DriverCmd::WaitSignalReady { reply } => match &self.relay_phase {
                RelayPhase::Authed => {
                    reply.send(Ok(())).ok();
                }
                RelayPhase::Fatal { code, message } => {
                    reply
                        .send(Err(P2pError::Signal {
                            code: (*code).to_owned(),
                            message: message.clone(),
                        }))
                        .ok();
                }
                RelayPhase::Waiting => self.ready_waiters.push(reply),
            },
            DriverCmd::StunResolved { target } => {
                let (buf, len) = encode_sockaddr_stack(SocketAddr::V4(target));
                self.lib.ep_set_local_addrs(self.ep, &self.local_addrs_buf, &buf[..len], now_ns);
            }
            DriverCmd::Dial { req_id, peer_id, protocol, timeout_ms, endpoint_inner, reply } => {
                self.handle_dial(req_id, peer_id, protocol, timeout_ms, endpoint_inner, reply);
            }
            DriverCmd::CancelDial { req_id } => {
                let mut abort_id = None;
                for (&cid, conn) in &mut self.conns {
                    let before = conn.waiters.len();
                    conn.waiters.retain(|(id, _)| *id != req_id);
                    if conn.waiters.len() != before && !conn.connected && conn.waiters.is_empty() {
                        abort_id = Some(cid);
                        break;
                    }
                }
                if let Some(cid) = abort_id {
                    self.close_conn(cid, Some(CloseReason::Aborted));
                }
            }
            DriverCmd::DisconnectPeer { peer_id, protocol } => {
                let ids: Vec<u64> = self
                    .conns
                    .iter()
                    .filter(|(_, c)| c.peer_id == peer_id && c.protocol == protocol)
                    .map(|(&cid, _)| cid)
                    .collect();
                for cid in ids {
                    self.close_conn(cid, Some(CloseReason::LocalClose));
                }
            }
            DriverCmd::PairStart { req_id, token, role, name, platform, timeout_ms, reply } => {
                let (rc, op_id) = self.lib.ep_pair_start(
                    self.ep,
                    token.as_bytes(),
                    role.as_bytes(),
                    name.as_bytes(),
                    platform.as_bytes(),
                    timeout_ms,
                    now_unix_secs(),
                    now_ns,
                );
                if rc == BP_OK && op_id != 0 {
                    self.pair_by_req.insert(req_id, op_id);
                    self.pairs.insert(op_id, PendingPair { req_id, reply });
                } else {
                    let err = if rc == BP_ERR_INVALID_FORMAT {
                        P2pError::InvalidArgument("invalid pairing token or metadata".into())
                    } else {
                        P2pError::PairFailed(format!("bp_ep_pair_start failed (code {rc})"))
                    };
                    reply.send(Err(err)).ok();
                }
            }
            DriverCmd::CancelPair { req_id } => {
                if let Some(op_id) = self.pair_by_req.remove(&req_id) {
                    self.pairs.remove(&op_id);
                    self.lib.ep_pair_cancel(self.ep, op_id, now_ns);
                }
            }
            DriverCmd::OpenStream { conn_id, conn_life, reply } => {
                let Some(conn) = self.conns.get_mut(&conn_id) else {
                    reply
                        .send(Err(P2pError::Closed {
                            reason: CloseReason::LocalClose,
                            retryable: true,
                        }))
                        .ok();
                    return;
                };
                let rc = self.lib.ep_stream_open(self.ep, conn_id);
                if rc < 0 || rc > i32::from(u16::MAX) {
                    let err = if rc == BP_ERR_CLOSED {
                        P2pError::Closed { reason: CloseReason::RemoteClose, retryable: true }
                    } else {
                        P2pError::ConnectFailed(format!("bp_ep_stream_open failed (code {rc})"))
                    };
                    reply.send(Err(err)).ok();
                    return;
                }
                let stream_id = rc as u16;
                let shared = Arc::new(StreamShared::new());
                conn.streams.insert(stream_id, Arc::clone(&shared));
                conn.active_streams.store(conn.streams.len(), Ordering::Release);
                let stream = P2pStream::new(
                    conn_id,
                    stream_id,
                    shared,
                    self.cmd_tx.clone(),
                    Arc::clone(&self.poller),
                    conn_life,
                );
                reply.send(Ok(stream)).ok();
            }
            DriverCmd::FlushTx { conn_id } => {
                self.flush_conn_tx(conn_id);
            }
            DriverCmd::RxConsumed { conn_id, stream_id, bytes } => {
                if self.conns.contains_key(&conn_id) {
                    self.lib.ep_stream_credit(self.ep, conn_id, stream_id, bytes, now_ns);
                }
            }
            DriverCmd::CloseStream { conn_id, stream_id, evict } => {
                if let Some(conn) = self.conns.get(&conn_id) {
                    self.lib.ep_stream_close(self.ep, conn_id, stream_id, now_ns);
                    let credit = conn
                        .streams
                        .get(&stream_id)
                        .map_or(0, |s| s.mark_fin_sent());
                    if credit > 0 {
                        self.lib.ep_stream_credit(self.ep, conn_id, stream_id, credit, now_ns);
                    }
                    if evict {
                        self.evict_stream_now(conn_id, stream_id);
                    }
                }
            }
            DriverCmd::ResetStream { conn_id, stream_id, code, evict } => {
                if self.conns.contains_key(&conn_id) {
                    self.lib.ep_stream_reset(self.ep, conn_id, stream_id, code, now_ns);
                    if evict {
                        self.evict_stream_now(conn_id, stream_id);
                    }
                }
            }
            DriverCmd::EvictStream { conn_id, stream_id } => {
                self.evict_stream_now(conn_id, stream_id);
            }
            DriverCmd::CloseConn { conn_id, abort_reason, done } => {
                self.close_conn(conn_id, abort_reason);
                if let Some(tx) = done {
                    self.drain_ep();
                    self.pump_ws();
                    tx.send(()).ok();
                }
            }
            DriverCmd::DescribeConn { conn_id, reply } => {
                let mut buf = [0u8; 97];
                let rc = self.lib.ep_conn_describe(self.ep, conn_id, &mut buf);
                let info = (rc > 0).then(|| decode_path_info(&buf[..rc as usize])).flatten();
                reply.send(info).ok();
            }
            DriverCmd::Shutdown { .. } => {}
        }
    }

    fn handle_dial(
        &mut self,
        req_id: u64,
        peer_id: [u8; 32],
        protocol: String,
        timeout_ms: u64,
        endpoint_inner: Arc<EndpointInner>,
        reply: DialReply,
    ) {
        let cfg = encode_conn_config(DEFAULT_RX_HIGH_WATER_BYTES, true);
        let (rc, conn_id) = self.lib.ep_connect(
            self.ep,
            &peer_id,
            protocol.as_bytes(),
            &cfg,
            timeout_ms,
            now_unix_secs(),
            now_mono_ns(),
        );
        if (rc != BP_OK && rc != BP_EP_ALREADY_CONNECTED) || conn_id == 0 {
            reply
                .send(Err(P2pError::ConnectFailed(format!("bp_ep_connect failed (code {rc})"))))
                .ok();
            return;
        }
        if rc == BP_EP_ALREADY_CONNECTED {
            if let Some(conn) = self.conns.get(&conn_id)
                && !conn.closed.load(Ordering::Acquire)
                && let Some(life) = conn.life_weak.upgrade()
            {
                reply.send(Ok(conn.make_handle(life))).ok();
                return;
            }
            reply
                .send(Err(P2pError::Closed { reason: CloseReason::LocalClose, retryable: true }))
                .ok();
            return;
        }
        if let Some(existing) = self.conns.get_mut(&conn_id) {
            existing.waiters.push((req_id, reply));
            return;
        }
        let closed = Arc::new(AtomicBool::new(false));
        let life = Arc::new(ConnLifetime {
            conn_id,
            closed: Arc::clone(&closed),
            cmd_tx: self.cmd_tx.clone(),
            poller: Arc::clone(&self.poller),
            _endpoint: endpoint_inner,
        });
        let life_weak = Arc::downgrade(&life);
        self.conns.insert(
            conn_id,
            ActiveConn {
                conn_id,
                peer_id,
                protocol,
                connected: false,
                closed,
                close_info: Arc::new(Mutex::new(None)),
                active_streams: Arc::new(AtomicUsize::new(0)),
                pending_life: Some(life),
                life_weak,
                waiters: vec![(req_id, reply)],
                streams: HashMap::new(),
            },
        );
    }

    fn drain_udp(&mut self) {
        let now_ns = now_mono_ns();
        for is_v6 in [false, true] {
            for _ in 0..MAX_UDP_READS_PER_TICK {
                let recv = if is_v6 {
                    self.udp6.as_ref().map(|u| u.get().recv_from(&mut self.rx_udp_buf))
                } else {
                    self.udp4.as_ref().map(|u| u.get().recv_from(&mut self.rx_udp_buf))
                };
                match recv {
                    Some(Ok((n, from))) => {
                        let (addr_buf, addr_len) = encode_sockaddr_stack(from);
                        self.lib.ep_on_udp(
                            self.ep,
                            &addr_buf[..addr_len],
                            &self.rx_udp_buf[..n],
                            now_ns,
                        );
                    }
                    Some(Err(err)) if err.kind() == ErrorKind::Interrupted => continue,
                    _ => break,
                }
            }
        }
    }

    fn pump_ws(&mut self) -> (bool, bool) {
        self.ws_events.clear();
        let more_reads = self.ws.poll(&self.poller, &mut self.ws_events);
        if self.ws_events.is_empty() {
            return (false, more_reads);
        }
        let now_ns = now_mono_ns();
        for ev in self.ws_events.drain(..) {
            match ev {
                WsEvent::Open(idx) => {
                    self.lib.ep_on_ws_open(self.ep, idx, now_ns);
                }
                WsEvent::Text(idx, text) => {
                    self.lib.ep_on_ws_text(self.ep, idx, text.as_bytes(), now_ns);
                }
                WsEvent::Bin(idx, data) => {
                    self.lib.ep_on_ws_bin(self.ep, idx, &data, now_ns);
                }
                WsEvent::Closed { relay_idx, code, reason } => {
                    self.lib.ep_on_ws_closed(self.ep, relay_idx, code, reason.as_bytes(), now_ns);
                }
            }
        }
        (true, more_reads)
    }

    pub(super) fn close_conn(&mut self, conn_id: u64, abort_reason: Option<CloseReason>) {
        if !self.conns.contains_key(&conn_id) {
            return;
        }
        let now_ns = now_mono_ns();
        let (reason, abort) = match abort_reason {
            Some(r) => (r, true),
            None => (CloseReason::LocalClose, false),
        };
        self.lib.ep_disconnect(self.ep, conn_id, reason as u8, abort, now_ns);
        if abort {
            self.finalize_conn(conn_id, reason, false, false);
        }
    }

    pub(super) fn finalize_conn(&mut self, conn_id: u64, reason: CloseReason, retryable: bool, timed_out: bool) {
        let Some(conn) = self.conns.remove(&conn_id) else { return };
        *conn.close_info.lock().unwrap_or_else(PoisonError::into_inner) = Some((reason, retryable));
        conn.closed.store(true, Ordering::Release);
        for (_, reply) in conn.waiters {
            let err = if timed_out {
                P2pError::Timeout("p2p connect")
            } else {
                P2pError::Closed { reason, retryable }
            };
            reply.send(Err(err)).ok();
        }
        for stream in conn.streams.values() {
            stream.mark_conn_closed(reason, retryable);
        }
        conn.active_streams.store(0, Ordering::Release);
    }

    pub(super) fn evict_stream_now(&mut self, conn_id: u64, stream_id: u16) {
        if let Some(conn) = self.conns.get_mut(&conn_id)
            && conn.streams.remove(&stream_id).is_some()
        {
            conn.active_streams.store(conn.streams.len(), Ordering::Release);
        }
    }

    fn compute_wait_timeout(&self) -> Option<Duration> {
        let dl = self.lib.ep_next_deadline_ns(self.ep);
        if dl == BP_NO_DEADLINE {
            return None;
        }
        let now_ns = now_mono_ns();
        Some(if dl <= now_ns { Duration::ZERO } else { Duration::from_nanos(dl - now_ns) })
    }

    fn shutdown_all(&mut self) {
        let ids: Vec<u64> = self.conns.keys().copied().collect();
        for cid in ids {
            self.close_conn(cid, Some(CloseReason::Shutdown));
        }
        for (_, pending) in self.pairs.drain() {
            pending.reply.send(Err(P2pError::ConnectFailed("p2p driver stopped".into()))).ok();
        }
        self.pair_by_req.clear();
        for reply in self.ready_waiters.drain(..) {
            reply.send(Err(P2pError::ConnectFailed("p2p driver stopped".into()))).ok();
        }
        self.drain_ep();
        self.ws_events.clear();
        self.ws.poll(&self.poller, &mut self.ws_events);
        self.ws.close_all();
        if let Some(u4) = self.udp4.take() {
            let _ = u4.remove(|s| s);
        }
        if let Some(u6) = self.udp6.take() {
            let _ = u6.remove(|s| s);
        }
        self.lib.ep_free(self.ep);
    }
}