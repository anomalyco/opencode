//! The way into a terminal's worker: commands on a channel, and a wake for a worker that sleeps
//! on something else (the persistent PTY's socket) rather than on the channel.

#![cfg_attr(target_arch = "wasm32", forbid(unsafe_code))]

#[cfg(not(target_arch = "wasm32"))]
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::mpsc::Sender;

#[cfg(not(target_arch = "wasm32"))]
use crate::persistent_pty::Socket;
use crate::pty::WorkerCmd;

#[derive(Clone)]
pub(crate) struct Inbox {
    tx: Sender<WorkerCmd>,
    waker: Option<Arc<SocketWait>>,
}

impl Inbox {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn channel(tx: Sender<WorkerCmd>) -> Inbox {
        Inbox { tx, waker: None }
    }

    pub(crate) fn socket(tx: Sender<WorkerCmd>, wait: Arc<SocketWait>) -> Inbox {
        Inbox { tx, waker: Some(wait) }
    }

    pub(crate) fn send(&self, cmd: WorkerCmd) -> bool {
        let sent = self.tx.send(cmd).is_ok();
        if sent && let Some(w) = &self.waker {
            w.notify();
        }
        sent
    }

    /// Wakes the worker with nothing to do but look again (the UI read its snapshot).
    pub(crate) fn nudge(&self) {
        match &self.waker {
            Some(w) => w.notify(),
            None => {
                self.tx.send(WorkerCmd::Nudge).ok();
            }
        }
    }
}

/// A socket and the worker's wake, waited on together: the thread sleeps in the kernel until the
/// socket can be read (or written, while a frame waits to go out), a command arrives, or a
/// deadline passes. Natively it is `polling` (IOCP and AFD on Windows, epoll, kqueue); in a
/// browser, a task's wake (below).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct SocketWait {
    poller: polling::Poller,
}

#[cfg(not(target_arch = "wasm32"))]
impl SocketWait {
    const KEY: usize = 1;
    /// One registered socket plus the poller's internal notify event: 4 slots suffice and avoid
    /// allocating a fresh `polling::Events` buffer on every `WatchedSocket::wait` call.
    const WAIT_EVENTS_CAP: NonZeroUsize = NonZeroUsize::MIN.saturating_add(3);

    pub(crate) fn new() -> std::io::Result<SocketWait> {
        Ok(SocketWait { poller: polling::Poller::new()? })
    }

    pub(crate) fn notify(&self) {
        self.poller.notify().ok();
    }

    /// Starts watching `socket` (non-blocking from here on) and returns an owning guard that
    /// deregisters it before `socket` is dropped, including when the worker unwinds.
    pub(crate) fn watch(self: &Arc<Self>, socket: Socket) -> std::io::Result<WatchedSocket<'_>> {
        socket.set_nonblocking(true)?;
        if let Some(stream) = socket.tcp_ref() {
            // SAFETY: `WatchedSocket` owns `socket`, never exposes `&mut Socket` while registered so
            // the underlying `TcpStream` cannot be swapped or closed early, and calls `poller.delete`
            // in `deregister` (invoked from both `close_blocking` and `Drop`) before Rust drops
            // `self.socket`. If `WatchedSocket` is leaked via `mem::forget`, `socket` leaks with it.
            #[allow(unsafe_code)]
            unsafe { self.poller.add(stream, polling::Event::readable(Self::KEY)) }?;
        } else {
            let wake_wait = Arc::clone(self);
            socket.set_readiness_waker(Some(Arc::new(move || wake_wait.notify())));
        }
        Ok(WatchedSocket {
            reg: Registration::Registered(self),
            socket,
            events: polling::Events::with_capacity(Self::WAIT_EVENTS_CAP),
        })
    }
}

/// Explicit poller-registration state for [`WatchedSocket`].
#[cfg(not(target_arch = "wasm32"))]
enum Registration<'a> {
    Registered(&'a SocketWait),
    Detached,
}

/// Owns a registered persistent PTY [`Socket`] so every exit — normal return or panic unwind —
/// removes the socket from its [`SocketWait`] poller before dropping the socket handle.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct WatchedSocket<'a> {
    reg: Registration<'a>,
    socket: Socket,
    events: polling::Events,
}

#[cfg(not(target_arch = "wasm32"))]
impl WatchedSocket<'_> {
    pub(crate) fn read(&mut self) -> tungstenite::Result<tungstenite::Message> {
        self.socket.read()
    }

    pub(crate) fn send(&mut self, message: tungstenite::Message) -> tungstenite::Result<()> {
        self.socket.send(message)
    }

    pub(crate) fn flush(&mut self) -> tungstenite::Result<()> {
        self.socket.flush()
    }

    /// Sleeps until the socket is readable (or writable, with `write`), a notify, or `timeout`.
    pub(crate) fn wait(&mut self, write: bool, timeout: Option<std::time::Duration>) {
        let Registration::Registered(wait) = self.reg else {
            return;
        };
        if let Some(stream) = self.socket.tcp_ref() {
            if wait.poller.modify(stream, polling::Event::new(SocketWait::KEY, true, write)).is_err() {
                return;
            }
        } else if self.socket.p2p_has_readable() {
            return;
        }
        self.events.clear();
        wait.poller.wait(&mut self.events, timeout).ok();
    }

    fn deregister(&mut self) {
        if let Registration::Registered(wait) = std::mem::replace(&mut self.reg, Registration::Detached) {
            if let Some(stream) = self.socket.tcp_ref() {
                wait.poller.delete(stream).ok();
            } else {
                self.socket.set_readiness_waker(None);
            }
        }
    }

    /// Deregisters the socket from its poller, sets short read/write timeouts, switches it back to
    /// blocking mode, and sends a clean close frame before dropping it so closing over a dead link
    /// finishes promptly instead of stalling in OS TCP retransmission.
    pub(crate) fn close_blocking(mut self) {
        const CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);
        self.deregister();
        self.socket.set_write_timeout(Some(CLOSE_TIMEOUT)).ok();
        self.socket.set_read_timeout(Some(CLOSE_TIMEOUT)).ok();
        self.socket.set_nonblocking(false).ok();
        self.socket.close(None).ok();
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WatchedSocket<'_> {
    fn drop(&mut self) {
        self.deregister();
    }
}

/// The web's: the page's socket and the worker's commands both wake one task on the page's event
/// loop (`persistent_pty_web.rs`), which sleeps until one does or a deadline passes.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub(crate) struct SocketWait {
    woken: std::sync::atomic::AtomicBool,
    task: std::sync::Mutex<Option<std::task::Waker>>,
}

#[cfg(target_arch = "wasm32")]
impl SocketWait {
    pub(crate) fn new() -> std::io::Result<SocketWait> {
        Ok(SocketWait::default())
    }

    pub(crate) fn notify(&self) {
        if self.woken.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let task = self.task.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(task) = task {
            task.wake();
        }
    }

    /// Until a notify (a command, or the socket's listeners), or `timeout`.
    pub(crate) async fn wait(&self, timeout: Option<std::time::Duration>) {
        use std::sync::atomic::Ordering;
        use std::task::Poll;
        if self.woken.swap(false, Ordering::AcqRel) {
            return;
        }
        let mut timer: Option<TimerGuard> = None;
        std::future::poll_fn(|cx| {
            if self.woken.swap(false, Ordering::AcqRel) {
                return Poll::Ready(());
            }
            if timer.as_ref().is_some_and(|t| t.expired.get()) {
                let prev = self.task.lock().unwrap_or_else(|e| e.into_inner()).take();
                drop(prev);
                return Poll::Ready(());
            }
            let (ready, prev) = {
                let mut slot = self.task.lock().unwrap_or_else(|e| e.into_inner());
                if self.woken.swap(false, Ordering::AcqRel) {
                    (true, None)
                } else if slot.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
                    (false, None)
                } else {
                    (false, slot.replace(cx.waker().clone()))
                }
            };
            drop(prev);
            if ready {
                return Poll::Ready(());
            }
            if timer.is_none()
                && let Some(delay) = timeout
            {
                timer = set_timer(delay, cx.waker().clone());
            }
            Poll::Pending
        })
        .await;
    }
}

/// Cancels a pending `setTimeout` and frees its closure when `SocketWait::wait` wakes early or drops.
#[cfg(target_arch = "wasm32")]
struct TimerGuard {
    id: i32,
    expired: std::rc::Rc<std::cell::Cell<bool>>,
    _callback: wasm_bindgen::closure::Closure<dyn FnMut()>,
}

#[cfg(target_arch = "wasm32")]
impl Drop for TimerGuard {
    fn drop(&mut self) {
        if !self.expired.get()
            && let Some(window) = web_sys::window()
        {
            window.clear_timeout_with_handle(self.id);
        }
    }
}

/// Schedules `task` to wake once `delay` has passed; returns a guard that cancels on drop.
#[cfg(target_arch = "wasm32")]
fn set_timer(delay: std::time::Duration, task: std::task::Waker) -> Option<TimerGuard> {
    use wasm_bindgen::JsCast;
    let window = web_sys::window()?;
    let expired = std::rc::Rc::new(std::cell::Cell::new(false));
    let fired = std::rc::Rc::clone(&expired);
    let callback = wasm_bindgen::closure::Closure::once(move || {
        fired.set(true);
        task.wake();
    });
    let id = window
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            callback.as_ref().unchecked_ref(),
            delay.as_millis().min(i32::MAX as u128) as i32,
        )
        .ok()?;
    Some(TimerGuard { id, expired, _callback: callback })
}