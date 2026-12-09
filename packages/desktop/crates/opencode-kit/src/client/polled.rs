//! Unwind-safe RAII registration guard for [`polling::Poller`] sources.

use std::borrow::Borrow;
use std::io;
use std::net::TcpStream;
use std::sync::Arc;

use polling::{AsRawSource, AsSource, Event, Poller};
use socket2::Socket;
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

impl sealed::Sealed for Socket {}

impl PollSource for Socket {
    type Source = Socket;

    fn poll_source(&self) -> &Self::Source {
        self
    }
}

impl sealed::Sealed for WebSocket<MaybeTlsStream<TcpStream>> {}

impl PollSource for WebSocket<MaybeTlsStream<TcpStream>> {
    type Source = TcpStream;

    fn poll_source(&self) -> &Self::Source {
        tcp_ref(self)
    }
}

/// A WebSocket registered in a shared [`Poller`].
pub(crate) type PolledWebSocket = PolledSocket<WebSocket<MaybeTlsStream<TcpStream>>, Arc<Poller>>;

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
        // SAFETY: `PollSource` is sealed to types with a stable OS handle (`Socket` and
        // `WebSocket<MaybeTlsStream<TcpStream>>`). On `Ok(())`, `poller` and `inner` move into
        // `Self`, which withholds `&mut T` while `self.poller` is `Some` and calls
        // `poller.delete(inner.poll_source())` in `Drop` (before `self.inner` drops) or in
        // `delete()`/`deregister_mut()`. If `Self` is leaked via `mem::forget`, `inner` is leaked
        // with it and never dropped. On `Err`, nothing was registered in `poller`.
        #[allow(unsafe_code)]
        let res = unsafe { poller.borrow().add(inner.poll_source(), interest) };
        match res {
            Ok(()) => Ok(Self { poller: Some(poller), inner }),
            Err(err) => Err((inner, err)),
        }
    }

    /// Wraps `inner` without registering it in any poller (for callers that fall back to
    /// tick-based polling when poller setup or registration fails).
    pub(crate) fn unregistered(inner: T) -> Self {
        Self { poller: None, inner }
    }

    /// Returns a shared reference to the wrapped source.
    pub(crate) fn get_ref(&self) -> &T {
        &self.inner
    }

    /// Re-arms poller interest if this source is currently registered.
    pub(crate) fn modify(&self, interest: Event) -> io::Result<()> {
        match &self.poller {
            Some(poller) => poller.borrow().modify(self.inner.poll_source(), interest),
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
    pub(crate) fn tcp(&self) -> &TcpStream {
        tcp_ref(&self.inner)
    }

    pub(crate) fn read(&mut self) -> tungstenite::Result<Message> {
        self.inner.read()
    }

    pub(crate) fn write(&mut self, message: Message) -> tungstenite::Result<()> {
        self.inner.write(message)
    }

    pub(crate) fn send(&mut self, message: Message) -> tungstenite::Result<()> {
        self.inner.send(message)
    }

    pub(crate) fn flush(&mut self) -> tungstenite::Result<()> {
        self.inner.flush()
    }

    pub(crate) fn close(&mut self, code: Option<CloseFrame>) -> tungstenite::Result<()> {
        self.inner.close(code)
    }
}

impl<T: PollSource, P: Borrow<Poller>> Drop for PolledSocket<T, P> {
    fn drop(&mut self) {
        self.delete();
    }
}
