//! PsychoScript (JS) `Process` service (`Process.Spawn`, `Process.RunAsync`) built over [`super`] supervision.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{Completer, Data, JsError, JsFn, JsResult, JsVal};

use super::{
    Control, Encoding, End, Event, MAX_EXIT_ERROR_BYTES, MAX_OUTPUT_BYTES, Spec, launch,
    push_bounded, truncate_bounded,
};
use crate::bindings::{
    HostHandle, TypedCompleter, records::process_handle as handle_keys, services::process as binding,
};
use crate::js::{arg_opt_bool, arg_str, async_method, call_fn_val, map, method};

/// Upper bound on plugin-supplied process timeouts (~24.85 days; fits in `i32` ms and
/// avoids `Instant` addition overflow or leaking near-immortal timeout threads).
const MAX_TIMEOUT_S: f64 = 2_147_483.0;

/// Queued process output/exit events with tracked buffered UTF-8 byte budget and the set of
/// live process ids permitted to enqueue new events.
#[derive(Default)]
pub struct InboxQueue {
    events: Vec<(u64, Event)>,
    bytes: usize,
    accepted: HashSet<u64>,
}

fn event_bytes(event: &Event) -> usize {
    match event {
        Event::Output { text, .. } => text.len(),
        Event::OutputBytes { bytes, .. } => bytes.len(),
        Event::Exit { error, .. } => error.len(),
    }
}

/// Output and exits waiting for the next poll, by process id.
pub type Inbox = Arc<Mutex<InboxQueue>>;

/// One running process: its control, the VM that started it, its signals and its waiters.
pub struct Proc {
    pub vm: u64,
    pub detached: bool,
    pub control: Control,
    pub output: JsVal,
    pub output_bytes: JsVal,
    pub exited: JsVal,
    pub waiters: Vec<Completer>,
}

/// All supervised processes (`Spawn` and `RunAsync`) belonging to one plugin half.
#[derive(Default)]
pub struct Procs {
    procs: RefCell<HashMap<u64, Proc>>,
    inbox: Inbox,
    has_pending: Arc<AtomicBool>,
    runs: RefCell<Vec<(u64, bool, Control)>>,
}

impl Procs {
    /// Whether any process output or exit event is queued for draining (lock-free fast path).
    pub fn has_pending(&self) -> bool {
        self.has_pending.load(Ordering::Acquire)
    }

    /// Whether this half has any live non-detached spawned or `RunAsync` processes.
    pub fn is_busy(&self) -> bool {
        self.procs.borrow().values().any(|p| !p.detached)
            || self
                .runs
                .borrow()
                .iter()
                .any(|(_, detached, c)| !*detached && c.running())
    }

    /// What the host fires for this half's processes since the last poll: `(signal, args)`, and
    /// the waiters to resume. Exited processes are forgotten.
    pub fn drain(&self, vm: u64) -> Vec<(JsVal, Data)> {
        self.drain_bounded(vm, None).0
    }

    /// Like [`Self::drain`], capping deliveries for `vm` at `limit` while preserving strict FIFO
    /// order and returning `(deliveries, has_more)`.
    pub fn drain_bounded(&self, vm: u64, limit: Option<usize>) -> (Vec<(JsVal, Data)>, bool) {
        if !self.has_pending.load(Ordering::Acquire) {
            return (Vec::new(), false);
        }
        let (events, has_more, retired, discarded) = {
            let Ok(mut q) = self.inbox.lock() else {
                return (Vec::new(), false);
            };
            if q.events.is_empty() {
                q.bytes = 0;
                self.has_pending.store(false, Ordering::Release);
                return (Vec::new(), false);
            }
            match limit {
                None => {
                    let all = std::mem::take(&mut q.events);
                    q.bytes = 0;
                    self.has_pending.store(false, Ordering::Release);
                    (all, false, Vec::new(), Vec::new())
                }
                Some(cap) => {
                    let procs = self.procs.borrow();
                    let mut popped = Vec::with_capacity(cap.min(q.events.len()));
                    let mut kept = Vec::new();
                    let mut kept_bytes = 0usize;
                    let mut discarded = Vec::new();
                    let mut remaining_for_vm = false;
                    let mut old = std::mem::take(&mut q.events);
                    for (id, event) in old.drain(..) {
                        let Some(p) = procs.get(&id) else {
                            q.accepted.remove(&id);
                            discarded.push((id, event));
                            continue;
                        };
                        if p.vm != vm {
                            kept_bytes = kept_bytes.saturating_add(event_bytes(&event));
                            kept.push((id, event));
                        } else if popped.len() < cap {
                            popped.push((id, event));
                        } else {
                            remaining_for_vm = true;
                            kept_bytes = kept_bytes.saturating_add(event_bytes(&event));
                            kept.push((id, event));
                        }
                    }
                    q.events = kept;
                    q.bytes = kept_bytes;
                    self.has_pending.store(!q.events.is_empty(), Ordering::Release);
                    (popped, remaining_for_vm, old, discarded)
                }
            }
        };
        drop((retired, discarded));
        let mut out = Vec::new();
        let mut procs = self.procs.borrow_mut();
        for (id, event) in events {
            let Some(p) = procs.get_mut(&id).filter(|p| p.vm == vm) else {
                continue;
            };
            match event {
                Event::Output { stream, text } => out.push((
                    p.output.clone(),
                    Data::List(vec![
                        Data::String(if stream == 2 { "stderr" } else { "stdout" }.into()),
                        Data::String(text),
                    ]),
                )),
                Event::OutputBytes { stream, bytes } => out.push((
                    p.output_bytes.clone(),
                    Data::List(vec![
                        Data::String(if stream == 2 { "stderr" } else { "stdout" }.into()),
                        Data::Bytes(bytes),
                    ]),
                )),
                Event::Exit { code, error } => {
                    let (timed_out, killed) = stopped(Some(&p.control));
                    let exit = map([
                        ("code", code.map_or(Data::Nil, Data::Integer)),
                        (
                            "error",
                            if error.is_empty() {
                                Data::Nil
                            } else {
                                Data::String(error)
                            },
                        ),
                        ("timedOut", Data::Bool(timed_out)),
                        ("killed", Data::Bool(killed)),
                    ]);
                    out.push((p.exited.clone(), Data::List(vec![exit.clone()])));
                    if let Some(p) = procs.remove(&id) {
                        p.waiters
                            .into_iter()
                            .for_each(|w| w.complete(exit.clone()));
                    }
                }
            }
        }
        (out, has_more)
    }

    /// Kills every non-detached process of this half whose VM is not `keep_vm` (`RunAsync`'s too),
    /// and prunes any undrained inbox events belonging to reaped processes so disabled or asleep
    /// plugins never retain stdout/stderr buffers.
    /// Detached processes (`ProcessSpec.detached = true`) are dropped from tracking without killing.
    pub fn reap(&self, keep_vm: Option<u64>) {
        let mut procs = self.procs.borrow_mut();
        procs.retain(|_, p| {
            let keep = Some(p.vm) == keep_vm;
            if !keep && !p.detached {
                p.control.kill();
            }
            keep
        });
        let dropped = if let Ok(mut q) = self.inbox.lock() {
            // Retire reaped process ids atomically with pruning `q.events` so late worker
            // callbacks for reaped processes are dropped immediately and never refill the inbox.
            q.accepted.retain(|id| procs.contains_key(id));
            let mut kept = Vec::new();
            let mut kept_bytes = 0usize;
            let mut dropped = Vec::new();
            for (id, event) in q.events.drain(..) {
                if procs.contains_key(&id) {
                    kept_bytes = kept_bytes.saturating_add(event_bytes(&event));
                    kept.push((id, event));
                } else {
                    dropped.push((id, event));
                }
            }
            q.events = kept;
            q.bytes = kept_bytes;
            self.has_pending.store(!q.events.is_empty(), Ordering::Release);
            dropped
        } else {
            Vec::new()
        };
        drop(procs);
        drop(dropped);
        self.runs.borrow_mut().retain(|(vm, detached, control)| {
            let keep = Some(*vm) == keep_vm && control.running();
            if !keep && !*detached {
                control.kill();
            }
            keep
        });
    }
}

static NEXT: AtomicU64 = AtomicU64::new(1);

struct ProcessHost {
    procs: Rc<Procs>,
    get_vm: Rc<dyn Fn() -> u64>,
    script_signal: JsFn,
    get_waker: fn() -> Option<rune::Waker>,
}

impl binding::Service for ProcessHost {
    fn spawn(
        &self,
        ctx: &mut HostCtx<'_>,
        spec: spec::ProcessSpec,
    ) -> JsResult<HostHandle<spec::ProcessHandle>> {
        spawn(ctx, &self.procs, (self.get_vm)(), &self.script_signal, self.get_waker, spec)
            .map(HostHandle::new)
    }

    fn run_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        spec: spec::ProcessSpec,
        done: TypedCompleter<Data>,
    ) -> JsResult<()> {
        let owner = Rc::downgrade(&self.procs);
        run(spec, done, &owner, (self.get_vm)());
        Ok(())
    }
}

/// Populates the `Process` service object (`Spawn` and `RunAsync`).
pub fn build(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    half: spec::Half,
    procs: Rc<Procs>,
    get_vm: impl Fn() -> u64 + 'static,
    script_signal: JsFn,
    get_waker: fn() -> Option<rune::Waker>,
) -> JsResult<()> {
    let get_vm: Rc<dyn Fn() -> u64> = Rc::new(get_vm);
    binding::register(
        ctx,
        obj,
        half,
        Rc::new(ProcessHost { procs, get_vm, script_signal, get_waker }),
    )
}

fn spec_from_contract(s: spec::ProcessSpec, for_run: bool) -> Spec {
    let detached = s.detached.unwrap_or(false);
    Spec {
        program: s.program,
        args: s.args.unwrap_or_default(),
        env: s.env.unwrap_or_default().into_iter().collect(),
        cwd: s.cwd.unwrap_or_default(),
        stdin: s.stdin.unwrap_or_default().into_bytes(),
        keep_stdin: s.keep_stdin.unwrap_or(false),
        timeout: s
            .timeout
            .filter(|t| t.is_finite() && *t > 0.0 && *t <= MAX_TIMEOUT_S)
            .and_then(|t| Duration::try_from_secs_f64(t).ok()),
        encoding: s.encoding.map(|e| match e {
            spec::TextEncoding::Utf16le => Encoding::Utf16Le,
            spec::TextEncoding::Bytes => Encoding::Bytes,
            _ => Encoding::Utf8,
        }),
        stderr_file: s.stderr_file.unwrap_or(false),
        detached,
        capture_output: for_run || !detached,
    }
}

/// `ProcessExit.timedOut` and `.killed`, from how the supervisor saw it stop.
fn stopped(control: Option<&Control>) -> (bool, bool) {
    match control.and_then(Control::end) {
        Some(End::TimedOut) => (true, false),
        Some(End::Killed) => (false, true),
        None => (false, false),
    }
}

fn spawn(
    ctx: &mut HostCtx<'_>,
    procs: &Rc<Procs>,
    vm: u64,
    script_signal: &JsFn,
    get_waker: fn() -> Option<rune::Waker>,
    raw_spec: spec::ProcessSpec,
) -> JsResult<Val> {
    let spec = spec_from_contract(raw_spec, false);
    let detached = spec.detached;
    let sig_fn = script_signal.val(ctx);
    let output_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let output_bytes_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let exited_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let output = JsVal::pin(ctx, output_val)
        .ok_or_else(|| JsError::runtime("Process.Spawn: failed to pin Output signal"))?;
    let output_bytes = JsVal::pin(ctx, output_bytes_val)
        .ok_or_else(|| JsError::runtime("Process.Spawn: failed to pin OutputBytes signal"))?;
    let exited = JsVal::pin(ctx, exited_val)
        .ok_or_else(|| JsError::runtime("Process.Spawn: failed to pin Exited signal"))?;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut q) = procs.inbox.lock() {
        q.accepted.insert(id);
    }
    let inbox = procs.inbox.clone();
    let has_pending = procs.has_pending.clone();
    let waker = get_waker();
    let control = launch(spec, move |event| {
        let mut wake = false;
        let dropped_event = {
            let lock = inbox.lock();
            if let Ok(mut q) = lock {
                if !q.accepted.contains(&id) {
                    Some(event)
                } else {
                    match event {
                        Event::Output { stream, mut text } => {
                            let avail = MAX_OUTPUT_BYTES.saturating_sub(q.bytes);
                            if avail == 0 {
                                Some(Event::Output { stream, text })
                            } else {
                                truncate_bounded(&mut text, avail);
                                if !text.is_empty() {
                                    q.bytes = q.bytes.saturating_add(text.len());
                                    q.events.push((id, Event::Output { stream, text }));
                                    has_pending.store(true, Ordering::Release);
                                    wake = true;
                                    None
                                } else {
                                    Some(Event::Output { stream, text })
                                }
                            }
                        }
                        Event::OutputBytes { stream, mut bytes } => {
                            let avail = MAX_OUTPUT_BYTES.saturating_sub(q.bytes);
                            if avail == 0 {
                                Some(Event::OutputBytes { stream, bytes })
                            } else {
                                if bytes.len() > avail {
                                    bytes.truncate(avail);
                                    bytes.shrink_to_fit();
                                }
                                if !bytes.is_empty() {
                                    q.bytes = q.bytes.saturating_add(bytes.len());
                                    q.events.push((id, Event::OutputBytes { stream, bytes }));
                                    has_pending.store(true, Ordering::Release);
                                    wake = true;
                                    None
                                } else {
                                    Some(Event::OutputBytes { stream, bytes })
                                }
                            }
                        }
                        Event::Exit { code, mut error } => {
                            q.accepted.remove(&id);
                            truncate_bounded(&mut error, MAX_EXIT_ERROR_BYTES);
                            q.bytes = q.bytes.saturating_add(error.len());
                            q.events.push((id, Event::Exit { code, error }));
                            has_pending.store(true, Ordering::Release);
                            wake = true;
                            None
                        }
                    }
                }
            } else {
                Some(event)
            }
        };
        drop(dropped_event);
        if wake && let Some(w) = &waker {
            w();
        }
    });
    procs.procs.borrow_mut().insert(
        id,
        Proc {
            vm,
            detached,
            control: control.clone(),
            output,
            output_bytes,
            exited,
            waiters: Vec::new(),
        },
    );
    let h = ctx.new_object(9);
    ctx.obj_set(h, handle_keys::KEY_ID, Val::num(id as f64));
    ctx.obj_set(h, handle_keys::KEY_OUTPUT, output_val);
    ctx.obj_set(h, handle_keys::KEY_OUTPUT_BYTES, output_bytes_val);
    ctx.obj_set(h, handle_keys::KEY_EXITED, exited_val);
    let c = control.clone();
    method(ctx, h, handle_keys::KEY_RUNNING.as_str(), move |_, _| Ok(Val::bool(c.running())));
    let c = control.clone();
    method(ctx, h, handle_keys::KEY_WRITE.as_str(), move |ctx, args| {
        let text = arg_str(ctx, args, 0)?;
        let close = arg_opt_bool(args, 1)?.unwrap_or(false);
        Ok(Val::bool(c.write(text.as_bytes(), close)))
    });
    let c = control.clone();
    method(ctx, h, handle_keys::KEY_WRITE_BYTES.as_str(), move |ctx, args| {
        let bytes = crate::js::arg_bytes(ctx, args, 0)?;
        let close = arg_opt_bool(args, 1)?.unwrap_or(false);
        Ok(Val::bool(c.write(&bytes, close)))
    });
    let c = control;
    method(ctx, h, handle_keys::KEY_KILL.as_str(), move |_, _| {
        c.kill();
        Ok(Val::UNDEFINED)
    });
    let owner = Rc::downgrade(procs);
    async_method(ctx, h, handle_keys::KEY_WAIT_ASYNC.as_str(), move |_, _, done| {
        // A process that already exited drops done, which resolves the Promise with null.
        if let Some(h) = owner.upgrade()
            && let Some(p) = h.procs.borrow_mut().get_mut(&id)
        {
            p.waiters.push(done);
        }
        Ok(())
    })?;
    Ok(h)
}

/// `Process.RunAsync(spec)`: runs to the end, then resolves with a `ProcessOutput`.
fn run(
    raw_spec: spec::ProcessSpec,
    done: TypedCompleter<Data>,
    owner: &Weak<Procs>,
    vm: u64,
) {
    let spec = spec_from_contract(raw_spec, true);
    let detached = spec.detached;
    let is_bytes = spec.encoding == Some(Encoding::Bytes);
    struct RunBuf {
        stdout: String,
        stderr: String,
        stdout_b: Vec<u8>,
        stderr_b: Vec<u8>,
        done: Option<TypedCompleter<Data>>,
    }
    let out = Arc::new(Mutex::new(RunBuf {
        stdout: String::new(),
        stderr: String::new(),
        stdout_b: Vec::new(),
        stderr_b: Vec::new(),
        done: Some(done),
    }));
    let control: Arc<Mutex<Option<Control>>> = Arc::default();
    let held = control.clone();
    let launched = launch(spec, move |event| match event {
        Event::Output { stream: 2, text } => {
            let guard = out.lock();
            if let Ok(mut o) = guard {
                let limit = MAX_OUTPUT_BYTES.saturating_sub(o.stdout.len());
                push_bounded(&mut o.stderr, &text, limit);
            }
        }
        Event::Output { text, .. } => {
            let guard = out.lock();
            if let Ok(mut o) = guard {
                let limit = MAX_OUTPUT_BYTES.saturating_sub(o.stderr.len());
                push_bounded(&mut o.stdout, &text, limit);
            }
        }
        Event::OutputBytes { stream, bytes } => {
            let guard = out.lock();
            if let Ok(mut o) = guard {
                let used = o.stdout_b.len().saturating_add(o.stderr_b.len());
                let avail = MAX_OUTPUT_BYTES.saturating_sub(used);
                let take = bytes.len().min(avail);
                if take > 0 {
                    let dst = if stream == 2 { &mut o.stderr_b } else { &mut o.stdout_b };
                    dst.extend_from_slice(&bytes[..take]);
                }
            }
        }
        Event::Exit { code, mut error } => {
            truncate_bounded(&mut error, MAX_EXIT_ERROR_BYTES);
            let (stdout, stderr, stdout_b, stderr_b, done) = {
                let Ok(mut o) = out.lock() else { return };
                (
                    std::mem::take(&mut o.stdout),
                    std::mem::take(&mut o.stderr),
                    std::mem::take(&mut o.stdout_b),
                    std::mem::take(&mut o.stderr_b),
                    o.done.take(),
                )
            };
            if let Some(done) = done {
                let (timed_out, _) = held.lock().ok().map_or((false, false), |c| stopped(c.as_ref()));
                let mut fields = std::collections::BTreeMap::new();
                fields.insert("ok".to_owned(), Data::Bool(code == Some(0) && error.is_empty()));
                fields.insert("code".to_owned(), code.map_or(Data::Nil, Data::Integer));
                fields.insert("stdout".to_owned(), Data::String(stdout));
                fields.insert("stderr".to_owned(), Data::String(stderr));
                if !error.is_empty() {
                    fields.insert("error".to_owned(), Data::String(error));
                }
                fields.insert("timedOut".to_owned(), Data::Bool(timed_out));
                if is_bytes {
                    fields.insert("stdoutBytes".to_owned(), Data::Bytes(stdout_b));
                    fields.insert("stderrBytes".to_owned(), Data::Bytes(stderr_b));
                }
                done.resolve(Data::Map(fields));
            }
        }
    });
    let prev_control = control.lock().ok().and_then(|mut c| c.replace(launched.clone()));
    drop(prev_control);
    if let Some(procs) = owner.upgrade() {
        let mut runs = procs.runs.borrow_mut();
        runs.retain(|(_, _, c)| c.running());
        runs.push((vm, detached, launched));
    }
}
