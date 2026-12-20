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
    /// Keeps the bound loopback socket open until `stop` finishes its wake connect so the OS
    /// cannot recycle `addr.port()` between `serve` exiting and `close`.
    listener: Arc<TcpListener>,
    addr: SocketAddr,
    on_close: Rc<dyn Fn(u64, u64)>,
}

thread_local! {
    static LISTENERS: RefCell<HashMap<u64, Entry>> = RefCell::default();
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
        return;
    };
    stop(&entry.shared, entry.listener, entry.addr);
    (entry.on_close)(entry.vm, id);
}

/// Signals `serve` to exit and unblocks its `accept` call with a short loopback connect while
/// `listener` stays open so the OS cannot recycle `addr.port()` first.
///
/// Must run outside `LISTENERS` borrows and any mutex.
fn stop(shared: &Shared, listener: Arc<TcpListener>, addr: SocketAddr) {
    if shared.closed.swap(true, Ordering::AcqRel) {
        return;
    }
    shared.answered.notify_all();
    if addr.ip().is_loopback() && !shared.exited.load(Ordering::Acquire) {
        TcpStream::connect_timeout(&addr, Duration::from_millis(50)).ok();
    }
    drop(listener);
}

/// Fast check for whether any askpass listener is currently registered on this thread.
#[inline]
pub fn has_listeners() -> bool {
    LISTENERS.with_borrow(|all| !all.is_empty())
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
    for (shared, listener, addr) in stopped {
        stop(&shared, listener, addr);
    }
    out
}

/// Pushes `item` under a guard scoped to this call, so callers notify or wake strictly after
/// the mutex is released.
fn push_locked<T>(list: &Mutex<Vec<T>>, item: T) {
    let Ok(mut items) = list.lock() else { return };
    items.push(item);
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
        let nonblocking = stream.set_nonblocking(true).is_ok();
        let answer = wait(shared, &id, nonblocking.then_some(&stream));
        let blocking_ok = !nonblocking || stream.set_nonblocking(false).is_ok();
        if blocking_ok && let Some(value) = answer {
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

fn wait(shared: &Shared, id: &str, stream: Option<&TcpStream>) -> Option<String> {
    let started = Instant::now();
    let mut answers = shared.answers.lock().ok()?;
    while !shared.closed.load(Ordering::Acquire) && started.elapsed() < Duration::from_secs(300) {
        if let Some(at) = answers.iter().position(|(p, _)| p == id) {
            return answers.remove(at).1;
        }
        if stream.is_some_and(peer_disconnected) {
            return None;
        }
        answers = shared
            .answered
            .wait_timeout(answers, Duration::from_millis(100))
            .ok()?
            .0;
    }
    None
}
