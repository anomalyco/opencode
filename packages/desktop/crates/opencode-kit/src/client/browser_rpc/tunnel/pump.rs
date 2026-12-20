//! Bidirectional stream & WebSocket upgrade pumping helpers for [`super::proxy::TunnelProxy`].

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use super::super::framing::{is_http_101_response, write_status};
use super::super::http::{AbortHandle, AbortWaitLease};
use super::super::proxy_machine::{ReadEvent, ReadState};
use super::super::types::TUNNEL_CHUNK_BYTES;
use super::proxy::{MAX_WS_RESP_HEAD, POST_EOF_DRAIN_TIMEOUT, ProxyCtx};
use super::stream::UpstreamStream;
use crate::client::polled::{PolledSocket, SseTransport};

/// Fallback blocking read slice when non-blocking mode or poller registration is unavailable.
const CLIENT_POLL_SLICE: Duration = Duration::from_millis(500);

enum PollerInit {
    Ready(PolledTcpWait),
    Aborted,
    Unavailable,
}

/// Watches a cloned [`TcpStream`] in a private [`polling::Poller`] woken immediately by
/// [`AbortHandle::abort`] so client proxy reads and backpressured writes sleep at 0 Hz on macOS,
/// Linux, and Windows without relying on `shutdown(Shutdown::Both)` to unblock `recv`.
///
/// Reuses [`PolledSocket`] via `SseTransport::Plain` so deregistration runs before the cloned
/// handle drops and no new `unsafe` block is introduced.
struct PolledTcpWait {
    _abort_lease: AbortWaitLease,
    polled: PolledSocket<SseTransport, Arc<polling::Poller>>,
    events: polling::Events,
    poller: Arc<polling::Poller>,
    interest: polling::Event,
}

impl PolledTcpWait {
    fn try_register(stream: &TcpStream, abort: &AbortHandle, readable: bool) -> PollerInit {
        let Ok(poller) = polling::Poller::new().map(Arc::new) else {
            return PollerInit::Unavailable;
        };
        let Ok(cloned) = stream.try_clone() else {
            return PollerInit::Unavailable;
        };
        let interest = if readable { polling::Event::readable(0) } else { polling::Event::writable(0) };
        let Ok(polled) = PolledSocket::add(Arc::clone(&poller), SseTransport::Plain(cloned), interest) else {
            return PollerInit::Unavailable;
        };
        let weak = Arc::downgrade(&poller);
        let Some(abort_lease) = abort.register_waiter(move || {
            if let Some(p) = weak.upgrade() {
                p.notify().ok();
            }
        }) else {
            return PollerInit::Aborted;
        };
        let events = NonZeroUsize::new(1).map_or_else(polling::Events::new, polling::Events::with_capacity);
        PollerInit::Ready(Self { _abort_lease: abort_lease, polled, events, poller, interest })
    }

    fn wait(&mut self, abort: &AbortHandle) -> bool {
        if abort.is_aborted() || self.polled.modify(self.interest).is_err() {
            return false;
        }
        self.events.clear();
        !matches!(self.poller.wait(&mut self.events, None), Err(e) if e.kind() != ErrorKind::Interrupted)
    }
}

/// Switches a local proxy client socket into event-driven non-blocking reads backed by
/// [`PolledTcpWait`] (falling back to `CLIENT_POLL_SLICE` read timeouts if poller setup fails),
/// restoring blocking mode on drop when `restore_blocking` is true.
pub(super) struct ClientReadWait<'a> {
    stream: &'a TcpStream,
    wait: Option<PolledTcpWait>,
    restore_blocking: bool,
}

impl<'a> ClientReadWait<'a> {
    pub(super) fn enter(stream: &'a TcpStream, abort: &AbortHandle, restore_blocking: bool) -> Option<Self> {
        if abort.is_aborted() {
            return None;
        }
        if stream.set_read_timeout(None).is_ok() && stream.set_nonblocking(true).is_ok() {
            match PolledTcpWait::try_register(stream, abort, true) {
                PollerInit::Ready(wait) => {
                    return Some(Self { stream, wait: Some(wait), restore_blocking });
                }
                PollerInit::Aborted => {
                    if restore_blocking {
                        stream.set_nonblocking(false).ok();
                    }
                    return None;
                }
                PollerInit::Unavailable => {
                    stream.set_nonblocking(false).ok()?;
                }
            }
        }
        stream.set_read_timeout(Some(CLIENT_POLL_SLICE)).ok()?;
        Some(Self { stream, wait: None, restore_blocking: false })
    }

    pub(super) fn read(
        &mut self,
        ctx: &ProxyCtx,
        client_id: u64,
        buf: &mut [u8],
        abort: &AbortHandle,
    ) -> Option<usize> {
        loop {
            let mut s = self.stream;
            match s.read(buf) {
                Ok(n) => return Some(n),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                    if ctx.is_expired(client_id) || abort.is_aborted() {
                        return None;
                    }
                    if e.kind() != ErrorKind::Interrupted
                        && let Some(wait) = self.wait.as_mut()
                        && (!wait.wait(abort) || ctx.is_expired(client_id) || abort.is_aborted())
                    {
                        return None;
                    }
                }
                Err(_) => return None,
            }
        }
    }
}

impl Drop for ClientReadWait<'_> {
    fn drop(&mut self) {
        self.wait = None;
        if self.restore_blocking {
            self.stream.set_nonblocking(false).ok();
        }
    }
}

fn write_all_abortable(
    stream: &mut TcpStream,
    wait_slot: &mut Option<PolledTcpWait>,
    mut data: &[u8],
    abort: &AbortHandle,
) -> bool {
    while !data.is_empty() {
        match stream.write(data) {
            Ok(0) => return false,
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == ErrorKind::Interrupted => {
                if abort.is_aborted() {
                    return false;
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if abort.is_aborted() {
                    return false;
                }
                let wait = match wait_slot {
                    Some(w) => w,
                    None => match PolledTcpWait::try_register(stream, abort, false) {
                        PollerInit::Ready(w) => wait_slot.insert(w),
                        PollerInit::Aborted | PollerInit::Unavailable => return false,
                    },
                };
                if !wait.wait(abort) || abort.is_aborted() {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
    true
}

pub(super) enum WsHandshake {
    Upgraded,
    RejectedNot101,
    Closed,
}

pub(super) fn pump_bidirectional_stream(
    ctx: &ProxyCtx,
    client_id: u64,
    upstream: &UpstreamStream,
    prebuffered: &[u8],
    mut read_wait: ClientReadWait<'_>,
    abort: &AbortHandle,
) -> bool {
    if !prebuffered.is_empty() && upstream.write_all(prebuffered, abort).is_err() {
        return false;
    }
    let mut buf = vec![0u8; TUNNEL_CHUNK_BYTES];
    loop {
        match read_wait.read(ctx, client_id, &mut buf, abort) {
            Some(0) => {
                if ctx.is_expired(client_id) {
                    return false;
                }
                upstream.finish_write(abort).ok();
                return true;
            }
            Some(n) => {
                if upstream.write_all(&buf[..n], abort).is_err() {
                    return false;
                }
            }
            None => return false,
        }
    }
}

pub(super) fn await_ws_upgrade(
    upstream: &UpstreamStream,
    abort: &AbortHandle,
    client_write: &mut TcpStream,
) -> WsHandshake {
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 8192];
    loop {
        let Ok(n) = upstream.read(&mut tmp, abort) else {
            return WsHandshake::Closed;
        };
        if n > 0 {
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = &buf[..pos];
                let ok101 = is_http_101_response(head);
                if client_write.write_all(&buf).is_err() {
                    return WsHandshake::Closed;
                }
                return if ok101 { WsHandshake::Upgraded } else { WsHandshake::RejectedNot101 };
            }
            if buf.len() > MAX_WS_RESP_HEAD {
                write_status(client_write, "502 Bad Gateway").ok();
                return WsHandshake::Closed;
            }
        } else {
            if !buf.is_empty() {
                client_write.write_all(&buf).ok();
            }
            client_write.shutdown(Shutdown::Write).ok();
            return WsHandshake::Closed;
        }
    }
}

pub(super) fn drain_remote_to_client(
    ctx: &ProxyCtx,
    client_id: u64,
    upstream: &UpstreamStream,
    abort: &AbortHandle,
    client_write: &mut TcpStream,
) {
    let mut state = ReadState::Idle;
    let mut buf = vec![0u8; TUNNEL_CHUNK_BYTES];
    let mut write_wait = None;
    while state.step(ReadEvent::Pull) {
        match upstream.read(&mut buf, abort) {
            Ok(0) => {
                state.step(ReadEvent::Eof);
                client_write.shutdown(Shutdown::Write).ok();
                ctx.arm_post_eof(client_id, POST_EOF_DRAIN_TIMEOUT);
                break;
            }
            Ok(n) => {
                if !write_all_abortable(client_write, &mut write_wait, &buf[..n], abort) {
                    state.step(ReadEvent::Destroyed);
                    client_write.shutdown(Shutdown::Both).ok();
                    ctx.arm_post_eof(client_id, Duration::ZERO);
                    break;
                }
                state.step(ReadEvent::Chunk);
            }
            Err(_) => {
                state.step(ReadEvent::Destroyed);
                client_write.shutdown(Shutdown::Both).ok();
                ctx.arm_post_eof(client_id, Duration::ZERO);
                break;
            }
        }
    }
}
