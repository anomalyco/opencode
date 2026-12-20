//! `Askpass` (app half only): a loopback endpoint for `SSH_ASKPASS` (Desktop's `askpass.ts`).
//! `ssh` runs the app's own executable as its askpass helper, which sends each prompt here with
//! the listener's token and prints the answer the user gave. One prompt at a time, each for up
//! to 5 minutes; a helper that goes away clears its prompt. The endpoint runs on a thread of its
//! own until `Close` or its half goes.
//!
//! A listener's life on the UI thread is [`Listener`]: listening (with the prompt it shows, if
//! any) or closed. The thread hands it notes; the app half's poll steps it and fires the
//! listener's signals.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::net::Shutdown;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use opencode_plugin_spec as spec;
use rune::time::Instant;
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{Data, JsError, JsFn, JsResult};

use crate::bindings::{HostHandle, services::askpass as binding};
use crate::js::{arg_opt_str, arg_str, map, random_id, record};

/// What the endpoint's thread tells the UI thread.
enum Note {
    Prompt { id: String, text: String, confirm: bool },
    Cleared(String),
}

/// What the endpoint's thread and the UI thread share.
#[derive(Default)]
struct Shared {
    notes: Mutex<Vec<Note>>,
    /// Answers by prompt id; `None` cancels.
    answers: Mutex<Vec<(String, Option<String>)>>,
    answered: Condvar,
    closed: AtomicBool,
    /// Set once `serve` returns or unwinds so `stop` skips the loopback wake connect.
    exited: AtomicBool,
}

/// A listener as the UI thread steps it.
#[derive(Debug, PartialEq, Eq)]
enum Listener {
    Listening { prompt: Option<String> },
    Closed,
}

enum Event {
    Prompted(String),
    Cleared(String),
    Close,
}

#[derive(Debug, PartialEq, Eq)]
enum Effect {
    /// Fire `Prompted` for the prompt the note carries.
    Show,
    /// Fire `Cleared` with the prompt's id.
    Clear(String),
    /// Stop the endpoint's thread.
    Stop,
}

impl Listener {
    fn step(self, event: Event) -> (Listener, Vec<Effect>) {
        match (self, event) {
            (Listener::Closed, _) => (Listener::Closed, Vec::new()),
            (Listener::Listening { prompt }, Event::Close) => (
                Listener::Closed,
                prompt
                    .into_iter()
                    .map(Effect::Clear)
                    .chain([Effect::Stop])
                    .collect(),
            ),
            (Listener::Listening { .. }, Event::Prompted(id)) => {
                (Listener::Listening { prompt: Some(id) }, vec![Effect::Show])
            }
            (Listener::Listening { prompt: Some(p) }, Event::Cleared(id)) if p == id => {
                (Listener::Listening { prompt: None }, vec![Effect::Clear(id)])
            }
            (listening, Event::Cleared(_)) => (listening, Vec::new()),
        }
    }
}

struct Entry {
    owner: Weak<()>,
    vm: u64,
    state: Listener,
    shared: Arc<Shared>,
    /// Keeps the bound loopback socket open until a wake connect succeeds or `serve` exits so the
    /// OS cannot recycle `addr.port()` before shutdown completes.
    listener: Arc<TcpListener>,
    addr: SocketAddr,
    on_close: Rc<dyn Fn(u64, u64)>,
}

/// Per-attempt timeout for the loopback wake connect used to unblock `TcpListener::accept`.
const WAKE_CONNECT_TIMEOUT: Duration = Duration::from_millis(5);

/// Minimum delay before retrying a deferred wake connect after a failure (e.g. FD exhaustion or a
/// saturated listen backlog).
const WAKE_RETRY_BACKOFF: Duration = Duration::from_millis(250);

/// Maximum time to wait for a user answer to a single askpass prompt.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(300);

/// Fallback `peer_disconnected` poll interval when an event-driven EOF watcher is unavailable.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

struct PendingWake {
    shared: Arc<Shared>,
    /// Keeps the bound loopback socket open until a wake connect succeeds or `serve` exits so the
    /// OS cannot recycle `addr.port()` between retries.
    listener: Arc<TcpListener>,
    addr: SocketAddr,
    next_retry: Instant,
}

thread_local! {
    static LISTENERS: RefCell<HashMap<u64, Entry>> = RefCell::default();
    static PENDING_WAKES: RefCell<Vec<PendingWake>> = RefCell::default();
}

static NEXT: AtomicU64 = AtomicU64::new(1);

/// Builds the listener object in JS: its prompts as objects with `Respond`, over the raw
/// signals the host fires.
const LISTENER: &str = r#"
return (function(raw, rawCleared, respond, close, env, newSignal) {
  const listener = {
    Env: env,
    Prompted: newSignal(),
    Cleared: newSignal(),
    Close() {
      close();
    },
  };
  raw.Connect(function(d) {
    listener.Prompted.Fire({
      Id: d.id,
      Prompt: d.text,
      Secret: !d.confirm,
      Respond(answer) {
        respond(d.id, answer);
      },
    });
  });
  rawCleared.Connect(function(id) {
    listener.Cleared.Fire(id);
  });
  return listener;
});
"#;

/// Creates a named host signal in a plugin VM.
pub type SignalFactory = Box<dyn Fn(&mut HostCtx<'_>, &str) -> JsResult<Val>>;

/// Host callbacks and ownership handles passed into [`build`].
pub struct Bindings {
    pub owner: Rc<()>,
    pub get_vm: Box<dyn Fn() -> u64>,
    pub script_signal: JsFn,
    pub get_waker: fn() -> Option<rune::Waker>,
    pub make_signal: SignalFactory,
    pub on_listen: Box<dyn Fn(u64, u64)>,
    pub on_close: Rc<dyn Fn(u64, u64)>,
}

struct AskpassHost(Bindings);

impl binding::Service for AskpassHost {
    fn listen(&self, ctx: &mut HostCtx<'_>) -> JsResult<HostHandle<spec::AskpassListener>> {
        let vm = (self.0.get_vm)();
        listen(ctx, &self.0, vm).map(HostHandle::new)
    }
}

/// Populates the `Askpass` service object (`Askpass.Listen()`) for the given plugin `half`.
pub fn build(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, b: Bindings) -> JsResult<()> {
    binding::register(ctx, obj, half, Rc::new(AskpassHost(b)))
}

fn listen(ctx: &mut HostCtx<'_>, b: &Bindings, vm: u64) -> JsResult<Val> {
    retry_pending_wakes();
    let socket = Arc::new(
        TcpListener::bind("127.0.0.1:0")
            .map_err(|e| JsError::runtime(format!("Askpass.Listen: {e}")))?,
    );
    let addr = socket
        .local_addr()
        .map_err(|e| JsError::runtime(format!("Askpass.Listen: {e}")))?;
    let port = addr.port();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let token = random_id();
    let shared = Arc::new(Shared::default());
    let waker = (b.get_waker)();
    let (s, t, worker_socket) = (shared.clone(), token.clone(), socket.clone());
    std::thread::Builder::new()
        .name("plugin-askpass".into())
        .spawn(move || serve(&worker_socket, &t, &s, waker.as_ref()))
        .map_err(|e| JsError::runtime(format!("Askpass.Listen: {e}")))?;
    LISTENERS.with_borrow_mut(|l| {
        l.insert(
            id,
            Entry {
                owner: Rc::downgrade(&b.owner),
                vm,
                state: Listener::Listening { prompt: None },
                shared: shared.clone(),
                listener: socket,
                addr,
                on_close: b.on_close.clone(),
            },
        )
    });
    (b.on_listen)(vm, id);
    let exe = std::env::current_exe()
        .map(|p| {
            let s = p.display().to_string();
            #[cfg(windows)]
            if let Some(rest) = s.strip_prefix(r"\\?\")
                && !rest.as_bytes().get(..4).is_some_and(|h| h.eq_ignore_ascii_case(b"UNC\\"))
            {
                return rest.to_owned();
            }
            s
        })
        .unwrap_or_default();
    let display = std::env::var_os("DISPLAY")
        .map(|d| d.to_string_lossy().into_owned())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "opencode".into());
    let port_str = port.to_string();
    let env = record(ctx, 5, |e| {
        e.str("SSH_ASKPASS", &exe);
        e.str("SSH_ASKPASS_REQUIRE", "force");
        e.str("DISPLAY", &display);
        e.str("OPENCODE_SSH_ASKPASS_PORT", &port_str);
        e.str("OPENCODE_SSH_ASKPASS_TOKEN", &token);
    });
    let raw = (b.make_signal)(ctx, &format!("Askpass.{id}.Prompted"))?;
    let raw_cleared = (b.make_signal)(ctx, &format!("Askpass.{id}.Cleared"))?;
    let answers = shared;
    let respond = ctx.new_local_fn("respond", move |ctx, args| {
        let prompt = arg_str(ctx, args, 0).map_err(|e| e.to_val(ctx))?;
        let answer = arg_opt_str(ctx, args, 1).map_err(|e| e.to_val(ctx))?;
        // Pushed under the mutex, notified once it is free: `wait` re-checks the list under the
        // same mutex before every `wait_timeout`, so no wakeup is lost.
        push_locked(&answers.answers, (prompt, answer));
        answers.answered.notify_all();
        Ok(Val::UNDEFINED)
    });
    let close_fn = ctx.new_local_fn("close", move |_, _| {
        close(id);
        Ok(Val::UNDEFINED)
    });
    let new_signal = b.script_signal.val(ctx);
    crate::chunk::eval_call(
        ctx,
        "=@opencode/askpass",
        LISTENER,
        &[raw, raw_cleared, respond, close_fn, env, new_signal],
    )
}

/// Closes listener `id` (`Close`, or its half went away).
pub fn close(id: u64) {
    let Some(entry) = LISTENERS.with_borrow_mut(|l| {
        let mut e = l.remove(&id)?;
        let (_, effects) = std::mem::replace(&mut e.state, Listener::Closed).step(Event::Close);
        effects.contains(&Effect::Stop).then_some(e)
    }) else {
        retry_pending_wakes();
        return;
    };
    if stop(entry.shared, entry.listener, entry.addr).is_none() {
        retry_pending_wakes();
    }
    (entry.on_close)(entry.vm, id);
}

/// Signals `serve` to exit and unblocks its `accept` call with a short loopback connect while
/// `listener` stays open so the OS cannot recycle `addr.port()` first. Returns `Some(next_retry)`
/// when the connect fails while `serve` is still running and the entry is deferred to
/// `PENDING_WAKES`.
///
/// Must run outside `LISTENERS` and `PENDING_WAKES` borrows and any mutex.
fn stop(shared: Arc<Shared>, listener: Arc<TcpListener>, addr: SocketAddr) -> Option<Instant> {
    if shared.closed.swap(true, Ordering::AcqRel) {
        return None;
    }
    notify_waiters(&shared);
    let pending = try_wake(shared, listener, addr)?;
    let next_retry = pending.next_retry;
    enqueue_pending_wake(pending);
    Some(next_retry)
}

/// Signals `serve` to exit and defers its loopback wake connect until `next_retry` without calling
/// `connect_timeout`, used after an earlier stop in the same batch already failed.
///
/// Must run outside `LISTENERS` and `PENDING_WAKES` borrows and any mutex.
fn defer_stop(
    shared: Arc<Shared>,
    listener: Arc<TcpListener>,
    addr: SocketAddr,
    next_retry: Instant,
) {
    if shared.closed.swap(true, Ordering::AcqRel) {
        return;
    }
    notify_waiters(&shared);
    if !addr.ip().is_loopback() || shared.exited.load(Ordering::Acquire) {
        drop(listener);
        return;
    }
    enqueue_pending_wake(PendingWake {
        shared,
        listener,
        addr,
        next_retry,
    });
}

/// Attempts a single bounded loopback wake connect for an already-closed listener.
///
/// Returns `None` once the connect succeeds, `addr` is not loopback, or `serve` has exited
/// (dropping `listener`). Returns `Some(PendingWake)` when the connect fails while `serve` is
/// still running, keeping `listener` alive so `addr.port()` cannot be recycled before retry.
fn try_wake(
    shared: Arc<Shared>,
    listener: Arc<TcpListener>,
    addr: SocketAddr,
) -> Option<PendingWake> {
    if !addr.ip().is_loopback() || shared.exited.load(Ordering::Acquire) {
        drop(listener);
        return None;
    }
    if TcpStream::connect_timeout(&addr, WAKE_CONNECT_TIMEOUT).is_ok()
        || shared.exited.load(Ordering::Acquire)
    {
        drop(listener);
        return None;
    }
    Some(PendingWake {
        shared,
        listener,
        addr,
        next_retry: Instant::now() + WAKE_RETRY_BACKOFF,
    })
}

fn enqueue_pending_wake(wake: PendingWake) {
    PENDING_WAKES.with_borrow_mut(|pending| {
        pending.retain(|w| !w.shared.exited.load(Ordering::Acquire));
        pending.push(wake);
    });
}

/// Retries due deferred loopback wake connects and drops entries whose `serve` thread has already
/// exited. Stops attempting further connects in this call after one fails, backs off remaining
/// entries, and rotates the failed entry to the back so persistent FD exhaustion or a saturated
/// backlog caps UI stalls to one timeout without starving healthy listeners.
///
/// Must run outside `LISTENERS` and `PENDING_WAKES` borrows and any mutex.
pub fn retry_pending_wakes() {
    let pending = PENDING_WAKES.with_borrow_mut(std::mem::take);
    if pending.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut still_pending = Vec::new();
    let mut deferred_failed: Option<PendingWake> = None;
    for mut wake in pending {
        if wake.shared.exited.load(Ordering::Acquire) {
            continue;
        }
        if let Some(failed) = deferred_failed.as_ref() {
            if wake.next_retry < failed.next_retry {
                wake.next_retry = failed.next_retry;
            }
            still_pending.push(wake);
            continue;
        }
        if now < wake.next_retry {
            still_pending.push(wake);
            continue;
        }
        if let Some(retry) = try_wake(wake.shared, wake.listener, wake.addr) {
            deferred_failed = Some(retry);
        }
    }
    if still_pending.is_empty() && deferred_failed.is_none() {
        return;
    }
    PENDING_WAKES.with_borrow_mut(|pending| {
        pending.retain(|w| !w.shared.exited.load(Ordering::Acquire));
        pending.extend(still_pending.into_iter().chain(deferred_failed));
    });
}

/// Fast check for whether any askpass listener is registered or waiting for a deferred wake retry
/// on this thread.
#[inline]
pub fn has_listeners() -> bool {
    LISTENERS.with_borrow(|all| !all.is_empty())
        || PENDING_WAKES.with_borrow(|pending| !pending.is_empty())
}

/// Earliest scheduled retry deadline for deferred loopback wake connects on this thread.
#[inline]
pub fn next_retry_deadline() -> Option<Instant> {
    PENDING_WAKES.with_borrow(|pending| pending.iter().map(|w| w.next_retry).min())
}

/// The prompts that came and went for the listeners of `owner`'s VM `vm` since the last poll, as
/// `(signal name, payload)`. Closed listeners are forgotten.
pub fn drain(owner: &Rc<()>, vm: u64) -> Vec<(String, Data)> {
    let mut out = Vec::new();
    let mut stopped = Vec::new();
    LISTENERS.with_borrow_mut(|all| {
        for (id, e) in all.iter_mut().filter(|(_, e)| {
            e.vm == vm && e.owner.upgrade().is_some_and(|h| Rc::ptr_eq(&h, owner))
        }) {
            let notes = e
                .shared
                .notes
                .lock()
                .map(|mut n| std::mem::take(&mut *n))
                .unwrap_or_default();
            for note in notes {
                let (event, payload) = match note {
                    Note::Prompt { id: p, text, confirm } => (
                        Event::Prompted(p.clone()),
                        Some(map([
                            ("id", Data::String(p)),
                            ("text", Data::String(text)),
                            ("confirm", Data::Bool(confirm)),
                        ])),
                    ),
                    Note::Cleared(p) => (Event::Cleared(p), None),
                };
                let (next, effects) =
                    std::mem::replace(&mut e.state, Listener::Closed).step(event);
                e.state = next;
                for effect in effects {
                    match effect {
                        Effect::Show => out.push((
                            format!("Askpass.{id}.Prompted"),
                            payload.clone().unwrap_or(Data::Nil),
                        )),
                        Effect::Clear(p) => {
                            out.push((format!("Askpass.{id}.Cleared"), Data::String(p)))
                        }
                        Effect::Stop => {}
                    }
                }
            }
        }
        all.retain(|_, e| {
            let keep = e.state != Listener::Closed && e.owner.strong_count() > 0;
            if !keep {
                stopped.push((e.shared.clone(), e.listener.clone(), e.addr));
            }
            keep
        });
    });
    let mut failed_next_retry: Option<Instant> = None;
    for (shared, listener, addr) in stopped {
        if let Some(next_retry) = failed_next_retry {
            defer_stop(shared, listener, addr, next_retry);
        } else {
            failed_next_retry = stop(shared, listener, addr);
        }
    }
    if failed_next_retry.is_none() {
        retry_pending_wakes();
    }
    out
}

/// Pushes `item` under a guard scoped to this call, so callers notify or wake strictly after
/// the mutex is released.
fn push_locked<T>(list: &Mutex<Vec<T>>, item: T) {
    let Ok(mut items) = list.lock() else { return };
    items.push(item);
}

/// Synchronizes an atomic wake flag (`closed` or `peer_gone`) with `wait`'s `Condvar` check by
/// taking and releasing `shared.answers` before notifying `shared.answered`.
fn notify_waiters(shared: &Shared) {
    drop(shared.answers.lock());
    shared.answered.notify_all();
}

/// Marks `serve` as exited on both normal return and unwind.
struct ExitGuard<'a>(&'a AtomicBool);

impl Drop for ExitGuard<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn serve(socket: &TcpListener, token: &str, shared: &Shared, waker: Option<&rune::Waker>) {
    let _exited = ExitGuard(&shared.exited);
    let mut next = 0u64;
    let note = |n: Note| {
        push_locked(&shared.notes, n);
        if let Some(w) = waker {
            w();
        }
    };
    while !shared.closed.load(Ordering::Acquire) {
        let stream = match socket.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                if shared.closed.load(Ordering::Acquire) {
                    break;
                }
                // Back off on transient accept errors (such as `EMFILE`, `ENFILE`, `WouldBlock`,
                // or `ConnectionAborted`) so a depleted descriptor table cannot spin the thread.
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        if shared.closed.load(Ordering::Acquire) {
            break;
        }
        stream.set_nonblocking(false).ok();
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let Ok(reading) = stream.try_clone() else {
            continue;
        };
        let mut line = String::new();
        if BufReader::new(reading)
            .take(16_384)
            .read_line(&mut line)
            .is_err()
            || !line.ends_with('\n')
        {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(line.trim()).unwrap_or_default();
        if v["token"].as_str() != Some(token) {
            continue;
        }
        next += 1;
        let id = format!("p{next}");
        note(Note::Prompt {
            id: id.clone(),
            text: v["text"].as_str().unwrap_or_default().to_owned(),
            confirm: v["confirm"].as_bool().unwrap_or(false),
        });
        if let Some(value) = wait(shared, &id, &stream) {
            let mut stream = stream;
            stream
                .write_all(format!("{}\n", serde_json::json!({ "value": value })).as_bytes())
                .ok();
        }
        note(Note::Cleared(id));
    }
}

/// Non-blocking check for whether the askpass helper exited and closed its socket.
fn peer_disconnected(stream: &TcpStream) -> bool {
    let mut buf = [0u8; 1];
    match stream.peek(&mut buf) {
        Ok(0) => true,
        Ok(_) => false,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock
                    | std::io::ErrorKind::Interrupted
                    | std::io::ErrorKind::TimedOut
            ) =>
        {
            false
        }
        Err(_) => true,
    }
}

/// Marks the wait finished and shuts down the read half on normal return or unwind so the scoped
/// EOF watcher unblocks before `std::thread::scope` joins it.
#[cfg(unix)]
struct WatcherGuard<'a> {
    done: &'a AtomicBool,
    stream: &'a TcpStream,
}

#[cfg(unix)]
impl Drop for WatcherGuard<'_> {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        self.stream.shutdown(Shutdown::Read).ok();
    }
}

#[cfg(unix)]
fn clone_blocking_reader(stream: &TcpStream) -> Option<TcpStream> {
    let eof = stream.try_clone().ok()?;
    eof.set_nonblocking(false).ok()?;
    eof.set_read_timeout(None).ok()?;
    Some(eof)
}

/// Blocks on `stream` until the askpass helper closes or resets its connection, then wakes `wait`.
#[cfg(unix)]
fn watch_peer_eof(
    mut stream: TcpStream,
    shared: &Shared,
    done: &AtomicBool,
    peer_gone: &AtomicBool,
) {
    let mut buf = [0u8; 64];
    while !done.load(Ordering::Acquire) {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    if !done.load(Ordering::Acquire) {
        peer_gone.store(true, Ordering::Release);
        notify_waiters(shared);
    }
}

#[cfg(unix)]
fn wait(shared: &Shared, id: &str, stream: &TcpStream) -> Option<String> {
    let started = Instant::now();
    let Some(eof) = clone_blocking_reader(stream) else {
        return wait_polling(shared, id, stream, started);
    };
    let done = AtomicBool::new(false);
    let peer_gone = AtomicBool::new(false);
    let done_ref = &done;
    let peer_gone_ref = &peer_gone;
    std::thread::scope(|scope| {
        if std::thread::Builder::new()
            .name("askpass-eof".into())
            .spawn_scoped(scope, move || {
                watch_peer_eof(eof, shared, done_ref, peer_gone_ref);
            })
            .is_err()
        {
            return wait_polling(shared, id, stream, started);
        }
        let _guard = WatcherGuard { done: done_ref, stream };
        wait_until_answered(shared, id, started, peer_gone_ref)
    })
}

#[cfg(not(unix))]
fn wait(shared: &Shared, id: &str, stream: &TcpStream) -> Option<String> {
    // Winsock2 `shutdown(SD_RECEIVE | SD_BOTH)` and closing a duplicated handle do not unblock a
    // pending synchronous `recv` while the peer holds the socket open, so under
    // `#![forbid(unsafe_code)]` a scoped blocking reader could stall `serve` (and a detached
    // reader could linger until `PROMPT_TIMEOUT`). Keep the bounded poll on non-Unix targets.
    wait_polling(shared, id, stream, Instant::now())
}

#[cfg(unix)]
fn wait_until_answered(
    shared: &Shared,
    id: &str,
    started: Instant,
    peer_gone: &AtomicBool,
) -> Option<String> {
    let mut answers = shared.answers.lock().ok()?;
    while !shared.closed.load(Ordering::Acquire) {
        if let Some(at) = answers.iter().position(|(p, _)| p == id) {
            return answers.remove(at).1;
        }
        if peer_gone.load(Ordering::Acquire) {
            return None;
        }
        let remaining = PROMPT_TIMEOUT.checked_sub(started.elapsed()).filter(|d| !d.is_zero())?;
        answers = shared.answered.wait_timeout(answers, remaining).ok()?.0;
    }
    None
}

fn wait_polling(
    shared: &Shared,
    id: &str,
    stream: &TcpStream,
    started: Instant,
) -> Option<String> {
    let nonblocking = stream.set_nonblocking(true).is_ok();
    let answer = wait_polling_loop(shared, id, started, nonblocking.then_some(stream));
    if nonblocking && stream.set_nonblocking(false).is_err() {
        return None;
    }
    answer
}

fn wait_polling_loop(
    shared: &Shared,
    id: &str,
    started: Instant,
    stream: Option<&TcpStream>,
) -> Option<String> {
    let mut answers = shared.answers.lock().ok()?;
    while !shared.closed.load(Ordering::Acquire) {
        if let Some(at) = answers.iter().position(|(p, _)| p == id) {
            return answers.remove(at).1;
        }
        if stream.is_some_and(peer_disconnected) {
            return None;
        }
        let remaining = PROMPT_TIMEOUT.checked_sub(started.elapsed()).filter(|d| !d.is_zero())?;
        answers = shared
            .answered
            .wait_timeout(answers, remaining.min(POLL_INTERVAL))
            .ok()?
            .0;
    }
    None
}
