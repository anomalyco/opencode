//! Poll-batch action draining, TX frame flushing, ICE restart, and deadline calculation.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::driver::Driver;
use super::{P2pConn, now_mono_ns};
use crate::codec::{PollAction, decode_poll_batch};
use crate::crypto::{hex_encode, random_bytes};
use crate::error::CloseReason;
use crate::ffi::{
    BP_ERR_BUF_TOO_SMALL, BP_ERR_CLOSED, BP_ERR_FULL, BP_ERR_WOULD_BLOCK, BP_NO_DEADLINE, BP_OK,
};
use crate::signal::OutboundSignal;
use crate::stream::StreamShared;

impl Driver {
    pub(super) fn flush_conn_tx(&mut self, conn_id: u64) -> bool {
        let Some(conn) = self.conns.get(&conn_id) else {
            return false;
        };
        let handle = conn.handle;
        let stream_entries: Vec<(u16, Arc<StreamShared>)> = conn
            .streams
            .iter()
            .filter(|(_, s)| s.has_tx_work())
            .map(|(&sid, s)| (sid, Arc::clone(s)))
            .collect();
        if stream_entries.is_empty() {
            return false;
        }
        let now_ns = now_mono_ns();
        let mut sent_any = false;
        for (sid, shared) in stream_entries {
            while let Some(frame) = shared.peek_tx_front() {
                let rc = self.lib.conn_send(self.engine, handle, sid, &frame, now_ns);
                if rc == BP_OK {
                    sent_any = true;
                    if shared.pop_tx_front() {
                        self.lib.conn_close_stream(self.engine, handle, sid, now_ns);
                    }
                    continue;
                }
                if rc == BP_ERR_FULL || rc == BP_ERR_WOULD_BLOCK {
                    break;
                }
                if rc == BP_ERR_CLOSED {
                    shared.mark_conn_closed(CloseReason::RemoteClose, true);
                } else {
                    let code = u16::try_from(rc.unsigned_abs()).unwrap_or(u16::MAX);
                    self.lib.conn_reset_stream(self.engine, handle, sid, code, now_ns);
                    shared.mark_reset(sid, code);
                    sent_any = true;
                }
                break;
            }
            if shared.is_evictable() {
                self.evict_stream_now(conn_id, sid);
            }
        }
        sent_any
    }

    pub(super) fn drain_conn(&mut self, conn_id: u64) {
        let mut need_ice_restart = false;
        let mut closed_event: Option<(CloseReason, bool)> = None;
        loop {
            let Some(handle) = self.conns.get(&conn_id).map(|c| c.handle) else { return };
            let n = self.lib.conn_poll_batch(self.engine, handle, &mut self.poll_buf);
            if n == 0 {
                break;
            }
            if n == BP_ERR_BUF_TOO_SMALL {
                let next = self.poll_buf.len().saturating_mul(2);
                self.poll_buf.resize(next, 0);
                continue;
            }
            if n < 0 {
                break;
            }
            let total = n as usize;
            let mut mismatch = false;
            let batch_buf = std::mem::take(&mut self.poll_buf);
            decode_poll_batch(&batch_buf[..total], |action| match action {
                PollAction::SendUdp { to, data } => {
                    self.udp_routes.insert(to, conn_id);
                    match to {
                        SocketAddr::V4(_) => {
                            if let Some(u4) = &self.udp4 {
                                u4.get().send_to(data, to).ok();
                            }
                        }
                        SocketAddr::V6(_) => {
                            if let Some(u6) = &self.udp6 {
                                u6.get().send_to(data, to).ok();
                            }
                        }
                    }
                }
                PollAction::SendRelay(data) => {
                    if let Some(conn) = self.conns.get(&conn_id) {
                        self.signal.send_relay(&conn.server_pub, data);
                    }
                }
                PollAction::SendSignal { kind, value } => {
                    if let Some(conn) = self.conns.get(&conn_id) {
                        let msg = match kind {
                            "offer" => Some(OutboundSignal::Offer {
                                to: &conn.peer_hex,
                                sdp: value,
                                protocol: Some(&conn.protocol),
                            }),
                            "answer" => {
                                Some(OutboundSignal::Answer { to: &conn.peer_hex, sdp: value })
                            }
                            "ice_restart" => {
                                Some(OutboundSignal::IceRestart { to: &conn.peer_hex, sdp: value })
                            }
                            "candidate" => Some(OutboundSignal::Candidate {
                                to: &conn.peer_hex,
                                candidate: value,
                            }),
                            _ => None,
                        };
                        if let Some(m) = msg {
                            self.signal.send_signal(m);
                        }
                    }
                }
                PollAction::Connected { peer_key } => {
                    if let Some(conn) = self.conns.get_mut(&conn_id) {
                        if let Some(pk) = peer_key
                            && pk != conn.server_pub
                        {
                            mismatch = true;
                            return;
                        }
                        conn.connected = true;
                        if let (Some(reply), Some(life)) =
                            (conn.connect_reply.take(), conn.life.take())
                        {
                            let p2p_conn = P2pConn {
                                conn_id: conn.conn_id,
                                server_pub: conn.server_pub,
                                closed: Arc::clone(&conn.closed),
                                close_info: Arc::clone(&conn.close_info),
                                active_streams: Arc::clone(&conn.active_streams),
                                life,
                            };
                            reply.send(Ok(p2p_conn)).ok();
                        }
                    }
                }
                PollAction::PathChanged => {}
                PollAction::Frame { stream_id, data } => {
                    // Only deliver to live client-opened streams; drop trailing frames for
                    // already-reset/evicted streams without re-allocating zombie entries.
                    if let Some(conn) = self.conns.get(&conn_id)
                        && let Some(s) = conn.streams.get(&stream_id)
                    {
                        s.push_rx(data.to_vec());
                    }
                }
                PollAction::StreamOpened => {}
                PollAction::StreamHalfClosed { stream_id } => {
                    if let Some(conn) = self.conns.get(&conn_id)
                        && let Some(s) = conn.streams.get(&stream_id)
                    {
                        s.mark_remote_eof();
                        if s.is_evictable() {
                            self.evict_stream_now(conn_id, stream_id);
                        }
                    }
                }
                PollAction::StreamReset { stream_id, code } => {
                    if let Some(conn) = self.conns.get(&conn_id)
                        && let Some(s) = conn.streams.get(&stream_id)
                    {
                        s.mark_reset(stream_id, code);
                        if s.is_evictable() {
                            self.evict_stream_now(conn_id, stream_id);
                        }
                    }
                }
                PollAction::HalfClosed => {
                    if let Some(conn) = self.conns.get(&conn_id) {
                        for s in conn.streams.values() {
                            s.mark_remote_eof();
                        }
                    }
                }
                PollAction::Closed { reason, retryable } => {
                    closed_event = Some((reason, retryable));
                }
                PollAction::NeedIceRestart => {
                    need_ice_restart = true;
                }
            })
            .ok();
            self.poll_buf = batch_buf;

            if mismatch {
                self.lib.conn_abort(self.engine, handle, CloseReason::IdentityMismatch as u8);
            }
            if let Some((reason, retryable)) = closed_event.take() {
                self.finalize_conn_removed(conn_id, reason, retryable);
                return;
            }
        }

        if need_ice_restart {
            self.trigger_ice_restart(conn_id);
        }
    }

    fn trigger_ice_restart(&mut self, conn_id: u64) {
        let Some(handle) = self.conns.get(&conn_id).map(|c| c.handle) else { return };
        let (Ok(u_raw), Ok(p_raw), Ok(tie_raw)) =
            (random_bytes::<4>(), random_bytes::<12>(), random_bytes::<8>())
        else {
            return;
        };
        let ufrag = hex_encode(&u_raw);
        let pwd = hex_encode(&p_raw);
        let tie = u64::from_le_bytes(tie_raw);
        let now_ns = now_mono_ns();
        loop {
            let rc = self.lib.conn_on_network_change(
                self.engine,
                handle,
                ufrag.as_bytes(),
                pwd.as_bytes(),
                tie,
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
        self.drain_conn(conn_id);
    }

    pub(super) fn compute_wait_timeout(&self) -> Option<Duration> {
        let now = Instant::now();
        let mut wait = self
            .signal
            .next_deadline()
            .map(|dl| dl.saturating_duration_since(now));

        let mut min_ns = BP_NO_DEADLINE;
        for conn in self.conns.values() {
            let dl = self.lib.conn_next_deadline_ns(self.engine, conn.handle);
            if dl < min_ns {
                min_ns = dl;
            }
        }
        if min_ns != BP_NO_DEADLINE {
            let now_ns = now_mono_ns();
            let conn_wait = if min_ns <= now_ns {
                Duration::ZERO
            } else {
                Duration::from_nanos(min_ns - now_ns)
            };
            wait = Some(wait.map_or(conn_wait, |w| w.min(conn_wait)));
        }
        wait
    }
}