//! Dedicated `polling::Poller` driver loop for UDP, STUN, signaling WS, and `bp_conn_*`.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use polling::{Event, Events, Poller};
use socket2::{Domain, Protocol, Socket, Type};

use super::{ConnLifetime, DriverCmd, EndpointInner, P2pConn, now_mono_ns, now_unix_secs};
use crate::codec::{ConnConfig, decode_path_info, encode_conn_config};
use crate::crypto::{Identity, hex_encode, random_bytes};
use crate::error::{CloseReason, P2pError};
use crate::ffi::{BP_CAND_HOST, BP_CAND_SRFLX, BP_ERR_BUF_TOO_SMALL, BloodP2pLib, Polled};
use crate::signal::{SignalClient, SignalEvent};
use crate::stream::{P2pStream, StreamShared};
use crate::stun::{self, StunMappedV4};

const KEY_UDP4: usize = 1;
const KEY_UDP6: usize = 2;
const KEY_SIGNAL: usize = 3;
const DEFAULT_RX_HIGH_WATER_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ENGINE_CONNS: u32 = 64;

pub(super) struct ActiveConn {
    pub(super) conn_id: u64,
    pub(super) handle: u64,
    pub(super) server_pub: [u8; 32],
    pub(super) peer_hex: String,
    pub(super) protocol: String,
    pub(super) connected: bool,
    pub(super) closed: Arc<AtomicBool>,
    pub(super) close_info: Arc<Mutex<Option<(CloseReason, bool)>>>,
    pub(super) active_streams: Arc<std::sync::atomic::AtomicUsize>,
    pub(super) life: Option<Arc<ConnLifetime>>,
    pub(super) connect_reply: Option<Sender<Result<P2pConn, P2pError>>>,
    pub(super) streams: HashMap<u16, Arc<StreamShared>>,
}

pub(super) struct Driver {
    pub(super) lib: Arc<BloodP2pLib>,
    pub(super) engine: u64,
    seed: [u8; 32],
    poller: Arc<Poller>,
    cmd_tx: Sender<DriverCmd>,
    pub(super) udp4: Option<Polled<UdpSocket>>,
    udp4_port: u16,
    pub(super) udp6: Option<Polled<UdpSocket>>,
    udp6_port: u16,
    ifaces_v4: Vec<Ipv4Addr>,
    ifaces_v6: Vec<Ipv6Addr>,
    srflx_v4: Option<StunMappedV4>,
    stun_tx_id: Option<[u8; 12]>,
    pub(super) signal: SignalClient,
    unusable: Arc<AtomicBool>,
    pub(super) conns: HashMap<u64, ActiveConn>,
    by_peer_hex: HashMap<String, Vec<u64>>,
    pub(super) udp_routes: HashMap<SocketAddr, u64>,
    pub(super) poll_buf: Vec<u8>,
    pub(super) sdp_buf: Vec<u8>,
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

#[allow(clippy::too_many_arguments)]
pub(super) fn run_driver(
    lib: Arc<BloodP2pLib>,
    identity: Identity,
    relays: Vec<String>,
    stun_addr: Option<String>,
    poller: Arc<Poller>,
    cmd_tx: Sender<DriverCmd>,
    cmd_rx: Receiver<DriverCmd>,
    boot_tx: Sender<Result<(), P2pError>>,
    unusable: Arc<AtomicBool>,
) {
    let engine = lib.engine_new(MAX_ENGINE_CONNS);
    if engine == 0 {
        boot_tx.send(Err(P2pError::ConnectFailed("bp_engine_new failed".into()))).ok();
        return;
    }

    let (udp4_raw, udp4_port) = match bind_udp4() {
        Ok(pair) => pair,
        Err(err) => {
            lib.engine_free(engine);
            boot_tx.send(Err(err)).ok();
            return;
        }
    };
    let udp4 = match Polled::add(Arc::clone(&poller), udp4_raw, |s| s, Event::readable(KEY_UDP4)) {
        Ok(p) => Some(p),
        Err(err) => {
            lib.engine_free(engine);
            boot_tx.send(Err(P2pError::Io(err))).ok();
            return;
        }
    };
    let (udp6, udp6_port) = match bind_udp6() {
        Some((s, port)) => match Polled::add(Arc::clone(&poller), s, |u| u, Event::readable(KEY_UDP6)) {
            Ok(p) => (Some(p), port),
            Err(_) => (None, 0),
        },
        None => (None, 0),
    };

    let seed = *identity.seed();
    let ifaces_v4 = stun::discover_local_v4();
    let ifaces_v6 = stun::discover_local_v6();
    let signal = SignalClient::new(relays, identity, KEY_SIGNAL);
    let mut driver = Driver {
        lib,
        engine,
        seed,
        poller: Arc::clone(&poller),
        cmd_tx: cmd_tx.clone(),
        udp4,
        udp4_port,
        udp6,
        udp6_port,
        ifaces_v4,
        ifaces_v6,
        srflx_v4: None,
        stun_tx_id: None,
        signal,
        unusable,
        conns: HashMap::new(),
        by_peer_hex: HashMap::new(),
        udp_routes: HashMap::new(),
        poll_buf: vec![0u8; 256 * 1024],
        sdp_buf: vec![0u8; 8 * 1024],
        rx_udp_buf: vec![0u8; 65_536],
    };

    boot_tx.send(Ok(())).ok();
    if let Some(addr) = stun_addr.filter(|_| driver.udp4.is_some()) {
        let _ = std::thread::Builder::new().name("opencode-p2p-stun".to_owned()).spawn(move || {
            if let Some(target) = stun::resolve_stun_v4(&addr)
                && cmd_tx.send(DriverCmd::StunResolved { target }).is_ok()
            {
                poller.notify().ok();
            }
        });
    }
    let done = driver.run_loop(cmd_rx);
    driver.shutdown_all();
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

            self.drain_udp4();
            self.drain_udp6();
            self.poll_signal();
            self.fire_timers();
            // Flush any outbound signals/relay frames queued by UDP or timers.
            self.poll_signal();

            let timeout = self.compute_wait_timeout();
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
                            KEY_SIGNAL => self.signal.on_poll_event(),
                            _ => {}
                        }
                    }
                }
                Err(ref e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }

    fn shutdown_all(&mut self) {
        let ids: Vec<u64> = self.conns.keys().copied().collect();
        for id in ids {
            self.close_conn(id, Some(CloseReason::Shutdown));
        }
        self.flush_signal_briefly();
        self.signal.close();
        if let Some(u4) = self.udp4.take() {
            let _ = u4.remove(|s| s);
        }
        if let Some(u6) = self.udp6.take() {
            let _ = u6.remove(|s| s);
        }
        self.lib.engine_free(self.engine);
    }

    fn handle_cmd(&mut self, cmd: DriverCmd) {
        match cmd {
            DriverCmd::AddRelays { relays } => self.signal.add_relays(&relays),
            DriverCmd::WaitSignalReady { reply } => self.signal.wait_ready(reply),
            DriverCmd::PairLookup { lookup_pub, reply } => {
                self.signal.send_pair_lookup(lookup_pub, reply);
            }
            DriverCmd::StunResolved { target } => {
                if self.srflx_v4.is_none()
                    && self.stun_tx_id.is_none()
                    && let Some(u4) = self.udp4.as_ref()
                    && let Ok(tx) = random_bytes::<12>()
                    && u4.get().send_to(&stun::build_binding_request(&tx), target).is_ok()
                {
                    self.stun_tx_id = Some(tx);
                }
            }
            DriverCmd::Dial { conn_id, server_pub, protocol, endpoint_inner, reply } => {
                self.dial_conn(conn_id, server_pub, protocol, endpoint_inner, reply);
            }
            DriverCmd::OpenStream { conn_id, conn_life, reply } => {
                self.open_stream(conn_id, conn_life, reply);
            }
            DriverCmd::FlushTx { conn_id } => {
                if self.flush_conn_tx(conn_id) {
                    self.drain_conn(conn_id);
                }
            }
            DriverCmd::RxConsumed { conn_id, stream_id, bytes } => {
                if let Some(handle) = self.conns.get(&conn_id).map(|c| c.handle) {
                    self.lib.conn_stream_rx_consumed(self.engine, handle, stream_id, bytes, now_mono_ns());
                    self.drain_conn(conn_id);
                }
            }
            DriverCmd::CloseStream { conn_id, stream_id, evict } => {
                if let Some(handle) = self.conns.get(&conn_id).map(|c| c.handle) {
                    self.lib.conn_close_stream(self.engine, handle, stream_id, now_mono_ns());
                    self.drain_conn(conn_id);
                }
                if evict {
                    self.evict_stream_now(conn_id, stream_id);
                }
            }
            DriverCmd::ResetStream { conn_id, stream_id, code, evict } => {
                if let Some(handle) = self.conns.get(&conn_id).map(|c| c.handle) {
                    self.lib.conn_reset_stream(self.engine, handle, stream_id, code, now_mono_ns());
                    self.drain_conn(conn_id);
                }
                if evict {
                    self.evict_stream_now(conn_id, stream_id);
                }
            }
            DriverCmd::EvictStream { conn_id, stream_id } => {
                self.evict_stream_if_done(conn_id, stream_id);
            }
            DriverCmd::CloseConn { conn_id, abort_reason, done } => {
                self.close_conn(conn_id, abort_reason);
                if let Some(tx) = done {
                    self.flush_signal_briefly();
                    tx.send(()).ok();
                }
            }
            DriverCmd::DescribeConn { conn_id, reply } => {
                let info = self.conns.get(&conn_id).and_then(|c| {
                    let mut buf = [0u8; 128];
                    let n = self.lib.conn_describe(self.engine, c.handle, &mut buf);
                    (n >= 29).then(|| decode_path_info(&buf[..n as usize])).flatten()
                });
                reply.send(info).ok();
            }
            DriverCmd::Shutdown { .. } => {}
        }
    }

    fn dial_conn(
        &mut self,
        conn_id: u64,
        server_pub: [u8; 32],
        protocol: String,
        endpoint_inner: Arc<EndpointInner>,
        reply: Sender<Result<P2pConn, P2pError>>,
    ) {
        if !self.signal.has_urls() {
            reply.send(Err(P2pError::ConnectFailed("no relay configured".into()))).ok();
            return;
        }
        let cfg = ConnConfig {
            protocol: Some(&protocol),
            max_stream_rx_bytes: Some(DEFAULT_RX_HIGH_WATER_BYTES),
            manual_rx_credit: Some(true),
            idle_timeout_ms: None,
        };
        let tlv = match encode_conn_config(&cfg) {
            Ok(v) => v,
            Err(err) => {
                reply.send(Err(err)).ok();
                return;
            }
        };
        let Ok(rng32) = random_bytes::<32>() else {
            reply.send(Err(P2pError::ConnectFailed("CSPRNG failed".into()))).ok();
            return;
        };
        let mut seed64 = [0u8; 64];
        seed64[..32].copy_from_slice(&self.seed);
        seed64[32..].copy_from_slice(&rng32);

        let now_ns = now_mono_ns();
        let handle = self.lib.conn_new_ex(
            self.engine,
            true,
            false,
            &seed64,
            &server_pub,
            &tlv,
            now_unix_secs(),
            now_ns,
        );
        seed64.fill(0);
        if handle == 0 {
            reply.send(Err(P2pError::ConnectFailed("bp_conn_new_ex failed".into()))).ok();
            return;
        }

        self.add_local_candidates(handle, now_ns);
        if let Err(err) = self.create_offer(handle, now_ns) {
            self.lib.conn_free(self.engine, handle);
            reply.send(Err(err)).ok();
            return;
        }
        if self.signal.is_authed() {
            self.lib.conn_set_relay_ready(self.engine, handle, true, now_ns);
        }

        let peer_hex = hex_encode(&server_pub);
        let closed = Arc::new(AtomicBool::new(false));
        let close_info = Arc::new(Mutex::new(None));
        let life = Arc::new(ConnLifetime {
            conn_id,
            closed: Arc::clone(&closed),
            cmd_tx: self.cmd_tx.clone(),
            poller: Arc::clone(&self.poller),
            _endpoint: endpoint_inner,
        });

        let active = ActiveConn {
            conn_id,
            handle,
            server_pub,
            peer_hex: peer_hex.clone(),
            protocol,
            connected: false,
            closed,
            close_info,
            active_streams: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            life: Some(life),
            connect_reply: Some(reply),
            streams: HashMap::new(),
        };
        self.conns.insert(conn_id, active);
        self.by_peer_hex.entry(peer_hex).or_default().push(conn_id);
        self.drain_conn(conn_id);
    }

    fn add_local_candidates(&self, handle: u64, now_ns: u64) {
        if self.udp4.is_some() && self.udp4_port > 0 {
            for &ip in &self.ifaces_v4 {
                let bytes = ip.octets();
                self.lib.conn_add_candidate_ex(
                    self.engine, handle, &bytes, self.udp4_port, BP_CAND_HOST, &[], 0, now_ns,
                );
            }
            if let Some(srflx) = self.srflx_v4 {
                let primary = self
                    .ifaces_v4
                    .iter()
                    .copied()
                    .find(|ip| !ip.is_loopback())
                    .unwrap_or(Ipv4Addr::LOCALHOST);
                let srflx_bytes = srflx.ip.octets();
                let rel_bytes = primary.octets();
                self.lib.conn_add_candidate_ex(
                    self.engine,
                    handle,
                    &srflx_bytes,
                    srflx.port,
                    BP_CAND_SRFLX,
                    &rel_bytes,
                    self.udp4_port,
                    now_ns,
                );
            }
        }
        if self.udp6.is_some() && self.udp6_port > 0 {
            for &ip in &self.ifaces_v6 {
                let bytes = ip.octets();
                self.lib.conn_add_candidate_ex(
                    self.engine, handle, &bytes, self.udp6_port, BP_CAND_HOST, &[], 0, now_ns,
                );
            }
        }
    }

    fn create_offer(&mut self, handle: u64, now_ns: u64) -> Result<(), P2pError> {
        loop {
            let rc = self.lib.conn_create_offer(self.engine, handle, now_ns, &mut self.sdp_buf);
            if rc == BP_ERR_BUF_TOO_SMALL {
                let next = self.sdp_buf.len().saturating_mul(2);
                self.sdp_buf.resize(next, 0);
                continue;
            }
            if rc < 0 {
                return Err(P2pError::ConnectFailed(format!("bp_conn_create_offer failed ({rc})")));
            }
            return Ok(());
        }
    }

    fn open_stream(
        &mut self,
        conn_id: u64,
        conn_life: Arc<ConnLifetime>,
        reply: Sender<Result<P2pStream, P2pError>>,
    ) {
        let Some(conn) = self.conns.get_mut(&conn_id) else {
            reply
                .send(Err(P2pError::Closed { reason: CloseReason::LocalClose, retryable: false }))
                .ok();
            return;
        };
        let rc = self.lib.conn_open_stream(self.engine, conn.handle);
        if rc < 0 {
            reply
                .send(Err(P2pError::Closed { reason: CloseReason::Aborted, retryable: true }))
                .ok();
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

    fn close_conn(&mut self, conn_id: u64, abort_reason: Option<CloseReason>) {
        let Some(handle) = self.conns.get(&conn_id).map(|c| c.handle) else {
            return;
        };
        let reason = abort_reason.unwrap_or(CloseReason::LocalClose);
        if let Some(r) = abort_reason {
            self.lib.conn_abort(self.engine, handle, r as u8);
        } else {
            self.lib.conn_close(self.engine, handle, now_mono_ns());
        }
        self.drain_conn(conn_id);
        self.finalize_conn_removed(conn_id, reason, false);
    }

    pub(super) fn finalize_conn_removed(&mut self, conn_id: u64, reason: CloseReason, retryable: bool) {
        let Some(mut conn) = self.conns.remove(&conn_id) else {
            return;
        };
        conn.closed.store(true, Ordering::Release);
        *conn.close_info.lock().unwrap_or_else(PoisonError::into_inner) = Some((reason, retryable));
        if let Some(reply) = conn.connect_reply.take() {
            reply.send(Err(P2pError::Closed { reason, retryable })).ok();
        }
        for s in conn.streams.values() {
            s.mark_conn_closed(reason, retryable);
        }
        conn.streams.clear();
        conn.active_streams.store(0, Ordering::Release);
        conn.life = None;
        if let Some(ids) = self.by_peer_hex.get_mut(&conn.peer_hex) {
            ids.retain(|&id| id != conn_id);
            if ids.is_empty() {
                self.by_peer_hex.remove(&conn.peer_hex);
            }
        }
        self.udp_routes.retain(|_, &mut cid| cid != conn_id);
        self.lib.conn_free(self.engine, conn.handle);
    }

    pub(super) fn evict_stream_now(&mut self, conn_id: u64, stream_id: u16) {
        if let Some(conn) = self.conns.get_mut(&conn_id)
            && conn.streams.remove(&stream_id).is_some()
        {
            conn.active_streams.store(conn.streams.len(), Ordering::Release);
        }
    }

    pub(super) fn evict_stream_if_done(&mut self, conn_id: u64, stream_id: u16) {
        if let Some(conn) = self.conns.get_mut(&conn_id)
            && conn.streams.get(&stream_id).is_some_and(|s| s.is_evictable())
        {
            conn.streams.remove(&stream_id);
            conn.active_streams.store(conn.streams.len(), Ordering::Release);
        }
    }

    fn flush_signal_briefly(&mut self) {
        let dl = Instant::now() + std::time::Duration::from_millis(100);
        while self.signal.has_pending_writes() && Instant::now() < dl {
            self.poll_signal();
            if self.signal.has_pending_writes() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    fn drain_udp4(&mut self) {
        loop {
            let (n, remote) = {
                let Some(u4) = self.udp4.as_ref() else { return };
                match u4.get().recv_from(&mut self.rx_udp_buf) {
                    Ok(pair) => pair,
                    Err(ref e) if e.kind() == ErrorKind::WouldBlock => return,
                    Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => return,
                }
            };
            if n == 0 {
                continue;
            }
            if let Some(tx_id) = self.stun_tx_id
                && self.rx_udp_buf[0] <= 3
                && let Some(mapped) = stun::parse_binding_response(&self.rx_udp_buf[..n], &tx_id)
            {
                self.srflx_v4 = Some(mapped);
                self.stun_tx_id = None;
                continue;
            }
            let SocketAddr::V4(remote_v4) = remote else { continue };
            let local_ip = stun::match_local_v4(&self.ifaces_v4, *remote_v4.ip());
            let local_be = u32::from_be_bytes(local_ip.octets());
            let remote_be = u32::from_be_bytes(remote_v4.ip().octets());
            let targets = self.resolve_udp_targets(remote, self.rx_udp_buf[0] <= 3);
            let now_ns = now_mono_ns();
            for cid in targets {
                if let Some(handle) = self.conns.get(&cid).map(|c| c.handle) {
                    self.lib.conn_on_udp_v4(
                        self.engine,
                        handle,
                        local_be,
                        self.udp4_port,
                        remote_be,
                        remote_v4.port(),
                        &self.rx_udp_buf[..n],
                        now_ns,
                    );
                    self.drain_conn(cid);
                    if self.flush_conn_tx(cid) {
                        self.drain_conn(cid);
                    }
                }
            }
        }
    }

    fn drain_udp6(&mut self) {
        loop {
            let (n, remote) = {
                let Some(u6) = self.udp6.as_ref() else { return };
                match u6.get().recv_from(&mut self.rx_udp_buf) {
                    Ok(pair) => pair,
                    Err(ref e) if e.kind() == ErrorKind::WouldBlock => return,
                    Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => return,
                }
            };
            if n == 0 {
                continue;
            }
            let SocketAddr::V6(remote_v6) = remote else { continue };
            let local_ip = stun::match_local_v6(&self.ifaces_v6, *remote_v6.ip());
            let local_bytes = local_ip.octets();
            let remote_bytes = remote_v6.ip().octets();
            let targets = self.resolve_udp_targets(remote, self.rx_udp_buf[0] <= 3);
            let now_ns = now_mono_ns();
            for cid in targets {
                if let Some(handle) = self.conns.get(&cid).map(|c| c.handle) {
                    self.lib.conn_on_udp_v6(
                        self.engine,
                        handle,
                        &local_bytes,
                        self.udp6_port,
                        &remote_bytes,
                        remote_v6.port(),
                        &self.rx_udp_buf[..n],
                        now_ns,
                    );
                    self.drain_conn(cid);
                    if self.flush_conn_tx(cid) {
                        self.drain_conn(cid);
                    }
                }
            }
        }
    }

    fn resolve_udp_targets(&self, remote: SocketAddr, is_stun: bool) -> Vec<u64> {
        if self.conns.len() == 1 {
            return self.conns.keys().copied().collect();
        }
        if let Some(&cid) = self.udp_routes.get(&remote) {
            return vec![cid];
        }
        if is_stun {
            return self.conns.keys().copied().collect();
        }
        Vec::new()
    }

    fn poll_signal(&mut self) {
        let evs = self.signal.poll(&self.poller, Instant::now());
        if self.signal.is_fatal() {
            self.unusable.store(true, Ordering::Release);
        }
        for ev in evs {
            self.handle_signal_event(ev);
        }
    }

    fn handle_signal_event(&mut self, ev: SignalEvent) {
        let now_ns = now_mono_ns();
        match ev {
            SignalEvent::StateChanged(authed) => {
                let ids: Vec<u64> = self.conns.keys().copied().collect();
                for cid in ids {
                    if let Some(handle) = self.conns.get(&cid).map(|c| c.handle) {
                        self.lib.conn_set_relay_ready(self.engine, handle, authed, now_ns);
                        self.drain_conn(cid);
                        if authed && self.flush_conn_tx(cid) {
                            self.drain_conn(cid);
                        }
                    }
                }
            }
            SignalEvent::Answer { from_hex, sdp } => {
                let cid = self.by_peer_hex.get(&from_hex).and_then(|ids| {
                    ids.iter().rev().copied().find(|id| self.conns.get(id).is_some_and(|c| !c.connected)).or_else(|| ids.last().copied())
                });
                if let Some(cid) = cid
                    && let Some(handle) = self.conns.get(&cid).map(|c| c.handle)
                {
                    self.lib.conn_on_answer(self.engine, handle, sdp.as_bytes(), now_ns);
                    self.drain_conn(cid);
                }
            }
            SignalEvent::Offer { from_hex, sdp } | SignalEvent::IceRestart { from_hex, sdp } => {
                if let Some(cid) = self.by_peer_hex.get(&from_hex).and_then(|ids| ids.last().copied())
                    && let Some(handle) = self.conns.get(&cid).map(|c| c.handle)
                {
                    loop {
                        let rc = self.lib.conn_on_offer(
                            self.engine,
                            handle,
                            sdp.as_bytes(),
                            now_ns,
                            &mut self.sdp_buf,
                        );
                        if rc == BP_ERR_BUF_TOO_SMALL {
                            let next = self.sdp_buf.len().saturating_mul(2);
                            self.sdp_buf.resize(next, 0);
                            continue;
                        }
                        break;
                    }
                    self.drain_conn(cid);
                }
            }
            SignalEvent::Candidate { from_hex, candidate } => {
                if let Some(cid) = self.by_peer_hex.get(&from_hex).and_then(|ids| ids.last().copied())
                    && let Some(handle) = self.conns.get(&cid).map(|c| c.handle)
                {
                    self.lib.conn_on_remote_candidate(
                        self.engine,
                        handle,
                        candidate.as_bytes(),
                        now_ns,
                    );
                    self.drain_conn(cid);
                }
            }
            SignalEvent::Reject { from_hex, reason, protocol } => {
                let cid = self.by_peer_hex.get(&from_hex).and_then(|ids| {
                    ids.iter().rev().copied().find(|id| {
                        self.conns.get(id).is_some_and(|c| !c.connected && protocol.as_deref().is_none_or(|p| p == c.protocol))
                    })
                });
                if let Some(cid) = cid {
                    self.close_conn(cid, Some(reason));
                }
            }
            SignalEvent::RelayData { from_key, payload } => {
                let from_hex = hex_encode(&from_key);
                if let Some(cid) = self.by_peer_hex.get(&from_hex).and_then(|ids| ids.last().copied())
                    && let Some(handle) = self.conns.get(&cid).map(|c| c.handle)
                {
                    self.lib.conn_on_relay(self.engine, handle, &payload, now_ns);
                    self.drain_conn(cid);
                    if self.flush_conn_tx(cid) {
                        self.drain_conn(cid);
                    }
                }
            }
        }
    }

    fn fire_timers(&mut self) {
        let now_ns = now_mono_ns();
        let ids: Vec<u64> = self.conns.keys().copied().collect();
        for cid in ids {
            let Some(handle) = self.conns.get(&cid).map(|c| c.handle) else { continue };
            let dl = self.lib.conn_next_deadline_ns(self.engine, handle);
            if dl <= now_ns {
                self.lib.conn_on_timer(self.engine, handle, now_ns);
                self.drain_conn(cid);
            }
            if self.flush_conn_tx(cid) {
                self.drain_conn(cid);
            }
        }
    }

}
