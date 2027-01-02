//! `bp_ep_poll` action draining, stream TX flushing, and relay/pairing error mapping.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::driver::{Driver, RelayPhase};
use super::now_mono_ns;
use crate::codec::{
    EpAction, PAIR_ERR_AUTH, PAIR_ERR_CANCELLED, PAIR_ERR_CLOSED, PAIR_ERR_CONN, PAIR_ERR_IDENTITY,
    PAIR_ERR_NOT_FOUND, PAIR_ERR_PROTOCOL, PAIR_ERR_RELAY, PAIR_ERR_TIMEOUT, PAIR_ERR_USED,
    RELAY_ERR_AUTH_FAILED, RELAY_ERR_DISCONNECTED, RELAY_ERR_DUPLICATE_LOGIN,
    RELAY_ERR_INVALID_AUTHED, RELAY_ERR_PROTOCOL, RELAY_ERR_TIMEOUT, RELAY_STATE_AUTHED,
    RELAY_STATE_FATAL, decode_ep_poll,
};
use crate::error::{CloseReason, P2pError, PairStatus};
use crate::ffi::{BP_ERR_BUF_TOO_SMALL, BP_ERR_CLOSED, BP_ERR_FULL, BP_ERR_WOULD_BLOCK, BP_OK};
use crate::stream::StreamShared;

const MAX_POLL_BUF_BYTES: usize = 16 * 1024 * 1024;

fn relay_err_code_str(code: u8) -> &'static str {
    match code {
        RELAY_ERR_DISCONNECTED => "disconnected",
        RELAY_ERR_TIMEOUT => "timeout",
        RELAY_ERR_INVALID_AUTHED => "invalid_authed",
        RELAY_ERR_AUTH_FAILED => "auth_failed",
        RELAY_ERR_DUPLICATE_LOGIN => "duplicate_login",
        RELAY_ERR_PROTOCOL => "protocol",
        _ => "unknown",
    }
}

fn map_pair_err(err_code: u8, close_reason: u8) -> P2pError {
    match err_code {
        PAIR_ERR_NOT_FOUND => P2pError::NotFound,
        PAIR_ERR_USED => P2pError::CodeUnavailable(PairStatus::Used),
        PAIR_ERR_CLOSED => P2pError::CodeUnavailable(PairStatus::Closed),
        PAIR_ERR_AUTH => P2pError::PairFailed("authentication or signature check failed".into()),
        PAIR_ERR_IDENTITY => P2pError::PairFailed("enrolled server identity mismatch".into()),
        PAIR_ERR_TIMEOUT => P2pError::Timeout("pair"),
        PAIR_ERR_CANCELLED => P2pError::PairFailed("pairing cancelled".into()),
        PAIR_ERR_CONN => {
            P2pError::Closed { reason: CloseReason::from_code(close_reason), retryable: false }
        }
        PAIR_ERR_PROTOCOL => P2pError::PairFailed("pairing protocol error".into()),
        PAIR_ERR_RELAY => P2pError::RelayUnavailable("pairing relay unavailable".into()),
        other => P2pError::PairFailed(format!("pairing failed (code {other})")),
    }
}

impl Driver {
    pub(super) fn flush_all_tx(&mut self) {
        let ids: Vec<u64> = self.conns.keys().copied().collect();
        for cid in ids {
            self.flush_conn_tx(cid);
        }
    }

    pub(super) fn flush_conn_tx(&mut self, conn_id: u64) {
        let Some(conn) = self.conns.get(&conn_id) else { return };
        let entries: Vec<(u16, Arc<StreamShared>)> = conn
            .streams
            .iter()
            .filter(|(_, s)| s.has_tx_work())
            .map(|(&sid, s)| (sid, Arc::clone(s)))
            .collect();
        if entries.is_empty() {
            return;
        }
        let now_ns = now_mono_ns();
        for (sid, shared) in entries {
            while let Some(frame) = shared.peek_tx_front() {
                let rc = self.lib.ep_stream_send(self.ep, conn_id, sid, &frame, now_ns);
                if rc == BP_OK {
                    if shared.pop_tx_front() {
                        self.lib.ep_stream_close(self.ep, conn_id, sid, now_ns);
                        let credit = shared.mark_fin_sent();
                        if credit > 0 {
                            self.lib.ep_stream_credit(self.ep, conn_id, sid, credit, now_ns);
                        }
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
                    self.lib.ep_stream_reset(self.ep, conn_id, sid, code, now_ns);
                    shared.mark_reset(sid, code);
                }
                break;
            }
            if shared.is_evictable() {
                self.evict_stream_now(conn_id, sid);
            }
        }
    }

    pub(super) fn drain_ep(&mut self) {
        loop {
            let n = self.lib.ep_poll(self.ep, &mut self.poll_buf);
            if n == 0 {
                break;
            }
            if n == BP_ERR_BUF_TOO_SMALL {
                if self.poll_buf.len() >= MAX_POLL_BUF_BYTES {
                    break;
                }
                let next = self.poll_buf.len().saturating_mul(2).min(MAX_POLL_BUF_BYTES);
                self.poll_buf.resize(next, 0);
                continue;
            }
            if n < 0 {
                break;
            }
            let total = n as usize;
            let batch = std::mem::take(&mut self.poll_buf);
            decode_ep_poll(&batch[..total], |action| self.apply_action(action)).ok();
            self.poll_buf = batch;
        }
    }

    fn apply_action(&mut self, action: EpAction<'_>) {
        match action {
            EpAction::WsConnect { relay_idx, url } => {
                self.ws.connect(relay_idx, url, &self.poller);
            }
            EpAction::WsSendText { relay_idx, text } => self.ws.send_text(relay_idx, text),
            EpAction::WsSendBin { relay_idx, data } => self.ws.send_bin(relay_idx, data),
            EpAction::WsClose { relay_idx, code } => self.ws.close(relay_idx, code),
            EpAction::UdpSend { to, data } => match to {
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
            },
            EpAction::Connected { conn_id, peer_id } => {
                let Some(conn) = self.conns.get_mut(&conn_id) else { return };
                if peer_id != conn.peer_id {
                    self.close_conn(conn_id, Some(CloseReason::IdentityMismatch));
                    return;
                }
                conn.connected = true;
                let life = conn.pending_life.take().or_else(|| conn.life_weak.upgrade());
                let waiters = std::mem::take(&mut conn.waiters);
                if let Some(life) = life {
                    for (_, reply) in waiters {
                        reply.send(Ok(conn.make_handle(Arc::clone(&life)))).ok();
                    }
                }
            }
            EpAction::Disconnected { conn_id, reason, retryable, timed_out } => {
                self.finalize_conn(conn_id, reason, retryable, timed_out);
            }
            EpAction::StreamData { conn_id, stream_id, data } => {
                let should_reset = self
                    .conns
                    .get(&conn_id)
                    .and_then(|conn| conn.streams.get(&stream_id))
                    .is_some_and(|s| s.push_rx(data));
                if should_reset {
                    self.lib.ep_stream_reset(self.ep, conn_id, stream_id, 0, now_mono_ns());
                    self.evict_stream_now(conn_id, stream_id);
                }
            }
            EpAction::StreamEof { conn_id, stream_id } => {
                if let Some(conn) = self.conns.get(&conn_id)
                    && let Some(s) = conn.streams.get(&stream_id)
                {
                    s.mark_remote_eof();
                    if s.is_evictable() {
                        self.evict_stream_now(conn_id, stream_id);
                    }
                }
            }
            EpAction::StreamReset { conn_id, stream_id, code } => {
                if let Some(conn) = self.conns.get(&conn_id)
                    && let Some(s) = conn.streams.get(&stream_id)
                {
                    s.mark_reset(stream_id, code);
                    if s.is_evictable() {
                        self.evict_stream_now(conn_id, stream_id);
                    }
                }
            }
            EpAction::PairDone { op_id, host_peer_id, body } => {
                if let Some(pending) = self.pairs.remove(&op_id) {
                    self.pair_by_req.remove(&pending.req_id);
                    pending.reply.send(Ok((host_peer_id, body.to_vec()))).ok();
                }
            }
            EpAction::PairFailed { op_id, err_code, close_reason } => {
                if let Some(pending) = self.pairs.remove(&op_id) {
                    self.pair_by_req.remove(&pending.req_id);
                    pending.reply.send(Err(map_pair_err(err_code, close_reason))).ok();
                }
            }
            EpAction::RelayStatus { state, err_code, url } => {
                if state == RELAY_STATE_AUTHED {
                    self.unusable.store(false, Ordering::Release);
                    self.relay_phase = RelayPhase::Authed;
                    for reply in self.ready_waiters.drain(..) {
                        reply.send(Ok(())).ok();
                    }
                } else if state == RELAY_STATE_FATAL {
                    let code = relay_err_code_str(err_code);
                    let message = if url.is_empty() {
                        format!("relay entered fatal state ({code})")
                    } else {
                        format!("relay {url} entered fatal state ({code})")
                    };
                    self.unusable.store(true, Ordering::Release);
                    for reply in self.ready_waiters.drain(..) {
                        reply
                            .send(Err(P2pError::Signal {
                                code: code.to_owned(),
                                message: message.clone(),
                            }))
                            .ok();
                    }
                    self.relay_phase = RelayPhase::Fatal { code, message };
                } else if !matches!(self.relay_phase, RelayPhase::Fatal { .. }) {
                    self.relay_phase = RelayPhase::Waiting;
                }
            }
        }
    }
}