//! Unwind-safe RAII registration guard for [`polling::Poller`] sources.

use std::borrow::Borrow;
use std::io;
use std::net::TcpStream;
use std::sync::Arc;

use polling::{AsRawSource, AsSource, Event, Poller};
use tungstenite::protocol::CloseFrame;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

/// Returns the underlying [`TcpStream`] of a plain or rustls-wrapped WebSocket.
pub(crate) fn tcp_ref(ws: &WebSocket<MaybeTlsStream<TcpStream>>) -> &TcpStream {
    match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::Rustls(s) => s.get_ref(),
        #[allow(unreachable_patterns)]
        _ => unreachable!(),
    }
}

/// Plain TCP or rustls-wrapped stream for native SSE connections registered in the shared
/// `opencode-events-rune` poller.
pub(crate) enum TcpSseTransport {
    Plain(TcpStream),
    Tls(Box<net_trust::TlsTcpStream>),
}

impl TcpSseTransport {
    pub(crate) fn tcp(&self) -> &TcpStream {
        match self {
            Self::Plain(s) => s,
            Self::Tls(s) => s.tcp(),
        }
    }

    pub(crate) fn is_tls(&self) -> bool {
        matches!(self, Self::Tls(_))
    }

    pub(crate) fn tls_wants_write(&self) -> bool {
        match self {
            Self::Plain(_) => false,
            Self::Tls(s) => s.wants_write(),
        }
    }
}

impl io::Read for TcpSseTransport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl io::Write for TcpSseTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

/// Native SSE stream transport before reactor attachment: TCP/TLS or direct `blood-p2p`.
pub(crate) enum SseTransport {
    Tcp(TcpSseTransport),
    P2p(opencode_p2p::P2pStream),
}

impl SseTransport {
    pub(crate) fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.tcp().set_read_timeout(timeout),
            Self::P2p(s) => {
                s.set_read_timeout(timeout);
                Ok(())
            }
        }
    }

    pub(crate) fn set_write_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.tcp().set_write_timeout(timeout),
            Self::P2p(s) => {
                s.set_write_timeout(timeout);
                Ok(())
            }
        }
    }

    pub(crate) fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.tcp().set_nonblocking(nonblocking),
            Self::P2p(s) => {
                s.set_nonblocking(nonblocking);
                Ok(())
            }
        }
    }
}

impl io::Read for SseTransport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(s) => s.read(buf),
            Self::P2p(s) => s.read(buf),
        }
    }
}

impl io::Write for SseTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(s) => s.write(buf),
            Self::P2p(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.flush(),
            Self::P2p(s) => s.flush(),
        }
    }
}

mod sealed {
    pub(crate) trait Sealed {}
}

/// Resource exposing a stable OS socket/FD that can be registered in a [`Poller`].
///
/// Sealed so only audited wrappers whose underlying OS handle stays fixed and open for the
/// lifetime of the value can be registered in [`PolledSocket`].
pub(crate) trait PollSource: sealed::Sealed {
    type Source: AsSource;

    fn poll_source(&self) -> &Self::Source;
}

impl sealed::Sealed for WebSocket<MaybeTlsStream<TcpStream>> {}

impl PollSource for WebSocket<MaybeTlsStream<TcpStream>> {
    type Source = TcpStream;

    fn poll_source(&self) -> &Self::Source {
        tcp_ref(self)
    }
}

impl sealed::Sealed for TcpSseTransport {}

impl PollSource for TcpSseTransport {
    type Source = TcpStream;

    fn poll_source(&self) -> &Self::Source {
        self.tcp()
    }
}

impl sealed::Sealed for Arc<TcpStream> {}

impl PollSource for Arc<TcpStream> {
    type Source = TcpStream;

    fn poll_source(&self) -> &Self::Source {
        self
    }
}

/// A WebSocket registered in a shared [`Poller`].
pub(crate) type PolledWebSocket = PolledSocket<WebSocket<MaybeTlsStream<TcpStream>>, Arc<Poller>>;

/// An SSE TCP/TLS transport registered in the shared `opencode-events-rune` [`Poller`].
pub(crate) type PolledSseStream = PolledSocket<TcpSseTransport, Arc<Poller>>;

/// Live SSE stream owned by the shared `opencode-events-rune` reactor.
pub(crate) enum SseReactorStream {
    Polled(PolledSseStream),
    P2p(opencode_p2p::P2pStream),
}

impl SseReactorStream {
    pub(crate) fn is_p2p(&self) -> bool {
        matches!(self, Self::P2p(_))
    }

    pub(crate) fn p2p_has_readable(&self) -> bool {
        match self {
            Self::P2p(s) => s.has_readable(),
            Self::Polled(_) => false,
        }
    }

    pub(crate) fn tls_wants_write(&self) -> bool {
        match self {
            Self::Polled(s) => s.tls_wants_write(),
            Self::P2p(_) => false,
        }
    }

    pub(crate) fn is_tls(&self) -> bool {
        match self {
            Self::Polled(s) => s.is_tls(),
            Self::P2p(_) => false,
        }
    }

    pub(crate) fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Polled(s) => s.read(buf),
            Self::P2p(s) => io::Read::read(s, buf),
        }
    }

    pub(crate) fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Polled(s) => s.flush(),
            Self::P2p(_) => Ok(()),
        }
    }

    pub(crate) fn modify(&self, interest: Event) -> io::Result<()> {
        match self {
            Self::Polled(s) => s.modify(interest),
            Self::P2p(_) => Ok(()),
        }
    }

    pub(crate) fn delete(&mut self) {
        match self {
            Self::Polled(s) => s.delete(),
            Self::P2p(s) => {
                s.set_readiness_waker(None);
                s.cancel();
            }
        }
    }
}

/// Owns a socket/stream together with the [`Poller`] handle it is registered in, guaranteeing
/// `poller.delete(...)` runs before the underlying OS handle is closed on both normal return and
/// panic unwind.
///
/// Mutable access to `inner` is withheld while registered so safe callers cannot swap or drop the
/// underlying handle out from under the poller.
pub(crate) struct PolledSocket<T: PollSource, P: Borrow<Poller>> {
    poller: Option<P>,
    inner: T,
}

impl<T: PollSource, P: Borrow<Poller>> PolledSocket<T, P> {
    /// Registers `inner` in `poller` with `interest`, returning the original `inner` and error if
    /// registration fails.
    pub(crate) fn add(poller: P, inner: T, interest: Event) -> Result<Self, (T, io::Error)>
    where
        for<'a> &'a T::Source: AsRawSource,
    {
        // SAFETY: `PollSource` is sealed to types with a stable OS handle
        // (`WebSocket<MaybeTlsStream<TcpStream>>`, `SseTransport`, and `Arc<TcpStream>`). On
        // `Ok(())`, `poller` and `inner` move into `Self`, which withholds `&mut T` while
        // `self.poller` is `Some` and calls `poller.delete(inner.poll_source())` in `Drop` (before
        // `self.inner` drops) or in `delete()`/`deregister_mut()`. If `Self` is leaked via
        // `mem::forget`, `inner` is leaked with it (keeping any `Arc<TcpStream>` refcount >= 1)
        // and never dropped. Callers must not pass a source already registered in the same
        // `poller`; on `Err` other than `AlreadyExists`, best-effort `delete` runs before `inner`
        // is returned to clear any partial backend entry inserted before a later failure.
        #[allow(unsafe_code)]
        let res = unsafe { poller.borrow().add(inner.poll_source(), interest) };
        match res {
            Ok(()) => Ok(Self { poller: Some(poller), inner }),
            Err(err) => {
                // `polling 3.11.0`'s `kqueue` and Windows IOCP backends insert into their internal
                // source table before the subsequent fallible `modify` / `update_packet` call.
                // Skip cleanup on `AlreadyExists` so an unrelated live registration is kept intact.
                if err.kind() != io::ErrorKind::AlreadyExists {
                    poller.borrow().delete(inner.poll_source()).ok();
                }
                Err((inner, err))
            }
        }
    }

    /// Re-arms poller interest if this source is currently registered.
    pub(crate) fn modify(&self, interest: Event) -> io::Result<()> {
        match &self.poller {
            Some(poller) => poller.borrow().modify(self.inner.poll_source(), interest),
            None => Err(io::Error::new(io::ErrorKind::NotConnected, "source is not registered in poller")),
        }
    }

    /// Wakes a blocked [`Poller::wait`] on the poller owning this source.
    #[cfg(windows)]
    pub(crate) fn notify_poller(&self) -> io::Result<()> {
        match &self.poller {
            Some(poller) => poller.borrow().notify(),
            None => Err(io::Error::new(io::ErrorKind::NotConnected, "source is not registered in poller")),
        }
    }

    /// Unregisters the source from the poller if still registered. Idempotent.
    pub(crate) fn delete(&mut self) {
        if let Some(poller) = self.poller.take() {
            poller.borrow().delete(self.inner.poll_source()).ok();
        }
    }

    /// Unregisters the source from the poller (if still registered) and returns mutable access to
    /// the inner resource.
    pub(crate) fn deregister_mut(&mut self) -> &mut T {
        self.delete();
        &mut self.inner
    }

}

impl<P: Borrow<Poller>> PolledSocket<WebSocket<MaybeTlsStream<TcpStream>>, P> {
    /// True when the underlying TLS stream has encrypted records waiting to flush to the socket.
    pub(crate) fn tls_wants_write(&self) -> bool {
        match self.inner.get_ref() {
            MaybeTlsStream::Plain(_) => false,
            MaybeTlsStream::Rustls(s) => s.conn.wants_write(),
            #[allow(unreachable_patterns)]
            _ => false,
        }
    }

    /// True when the underlying transport is TLS-wrapped.
    pub(crate) fn is_tls(&self) -> bool {
        matches!(self.inner.get_ref(), MaybeTlsStream::Rustls(_))
    }

    pub(crate) fn read(&mut self) -> tungstenite::Result<Message> {
        self.inner.read()
    }

    pub(crate) fn write(&mut self, message: Message) -> tungstenite::Result<()> {
        self.inner.write(message)
    }

    pub(crate) fn flush(&mut self) -> tungstenite::Result<()> {
        self.inner.flush()
    }

    pub(crate) fn close(&mut self, code: Option<CloseFrame>) -> tungstenite::Result<()> {
        self.inner.close(code)
    }
}

impl<P: Borrow<Poller>> PolledSocket<TcpSseTransport, P> {
    /// True when the underlying TLS stream has encrypted records waiting to flush to the socket.
    pub(crate) fn tls_wants_write(&self) -> bool {
        self.inner.tls_wants_write()
    }

    /// True when the underlying transport is TLS-wrapped.
    pub(crate) fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }

    pub(crate) fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        io::Read::read(&mut self.inner, buf)
    }

    pub(crate) fn flush(&mut self) -> io::Result<()> {
        io::Write::flush(&mut self.inner)
    }
}

impl<T: PollSource, P: Borrow<Poller>> Drop for PolledSocket<T, P> {
    fn drop(&mut self) {
        self.delete();
    }
}

/// Live native MCP WebSocket owned by the shared `opencode-mcp-rune` reactor: either a polled
/// TCP/TLS socket or a direct `blood-p2p` stream woken via `ReadinessWaker`.
pub(crate) enum McpReactorWebSocket {
    Polled(PolledWebSocket),
    P2p(Box<WebSocket<opencode_p2p::P2pStream>>),
}

impl McpReactorWebSocket {
    pub(crate) fn is_p2p(&self) -> bool {
        matches!(self, Self::P2p(_))
    }

    pub(crate) fn p2p_has_readable(&self) -> bool {
        match self {
            Self::P2p(ws) => ws.get_ref().has_readable(),
            Self::Polled(_) => false,
        }
    }

    pub(crate) fn tls_wants_write(&self) -> bool {
        match self {
            Self::Polled(ws) => ws.tls_wants_write(),
            Self::P2p(_) => false,
        }
    }

    pub(crate) fn is_tls(&self) -> bool {
        match self {
            Self::Polled(ws) => ws.is_tls(),
            Self::P2p(_) => false,
        }
    }

    pub(crate) fn read(&mut self) -> tungstenite::Result<Message> {
        match self {
            Self::Polled(ws) => ws.read(),
            Self::P2p(ws) => ws.read(),
        }
    }

    pub(crate) fn write(&mut self, message: Message) -> tungstenite::Result<()> {
        match self {
            Self::Polled(ws) => ws.write(message),
            Self::P2p(ws) => ws.write(message),
        }
    }

    pub(crate) fn flush(&mut self) -> tungstenite::Result<()> {
        match self {
            Self::Polled(ws) => ws.flush(),
            Self::P2p(ws) => ws.flush(),
        }
    }

    pub(crate) fn modify(&self, interest: Event) -> io::Result<()> {
        match self {
            Self::Polled(ws) => ws.modify(interest),
            Self::P2p(_) => Ok(()),
        }
    }

    pub(crate) fn delete(&mut self) {
        match self {
            Self::Polled(ws) => ws.delete(),
            Self::P2p(ws) => ws.get_ref().set_readiness_waker(None),
        }
    }

    pub(crate) fn close(&mut self, code: Option<CloseFrame>) -> tungstenite::Result<()> {
        match self {
            Self::Polled(ws) => ws.close(code),
            Self::P2p(ws) => ws.close(code),
        }
    }

    pub(crate) fn close_blocking(mut self, code: Option<CloseFrame>) {
        const CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);
        self.delete();
        match &mut self {
            Self::Polled(ws) => {
                let raw = ws.deregister_mut();
                let tcp = tcp_ref(raw);
                tcp.set_nonblocking(false).ok();
                tcp.set_write_timeout(Some(CLOSE_TIMEOUT)).ok();
                raw.close(code).ok();
                raw.flush().ok();
            }
            Self::P2p(ws) => {
                ws.get_ref().set_nonblocking(false);
                ws.get_ref().set_write_timeout(Some(CLOSE_TIMEOUT));
                ws.close(code).ok();
                ws.flush().ok();
                ws.get_ref().half_close();
            }
        }
    }

    pub(crate) fn half_close_p2p(&self) {
        if let Self::P2p(ws) = self {
            ws.get_ref().half_close();
        }
    }
}