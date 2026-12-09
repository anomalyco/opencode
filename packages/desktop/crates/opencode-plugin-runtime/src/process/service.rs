//! PsychoScript (JS) `Process` service (`Process.Spawn`, `Process.RunAsync`) built over [`super`] supervision.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Completer, Data, JsError, JsFn, JsResult, JsVal};

use super::{Control, Encoding, End, Event, Spec, launch};
use crate::bindings::{TypedCompleter, services::process as binding};
use crate::js::{arg_opt_bool, arg_str, arg_val, async_method, call_fn_val, map, method};

/// Upper bound on plugin-supplied process timeouts (~24.85 days; fits in `i32` ms and
/// avoids `Instant` addition overflow or leaking near-immortal timeout threads).
const MAX_TIMEOUT_S: f64 = 2_147_483.0;

/// Output and exits waiting for the next poll, by process id.
pub type Inbox = Arc<Mutex<Vec<(u64, Event)>>>;

/// One running process: its control, the VM that started it, its signals and its waiters.
pub struct Proc {
    pub vm: u64,
    pub detached: bool,
    pub control: Control,
    pub output: JsVal,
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
        let (events, has_more) = match self.inbox.lock() {
            Ok(mut q) => {
                if q.is_empty() {
                    self.has_pending.store(false, Ordering::Release);
                    return (Vec::new(), false);
                }
                match limit {
                    None => {
                        let all = std::mem::take(&mut *q);
                        self.has_pending.store(false, Ordering::Release);
                        (all, false)
                    }
                    Some(cap) => {
                        let procs = self.procs.borrow();
                        let mut popped = Vec::with_capacity(cap.min(q.len()));
                        let mut kept = Vec::new();
                        let mut remaining_for_vm = false;
                        for (id, event) in std::mem::take(&mut *q) {
                            let Some(p) = procs.get(&id) else { continue };
                            if p.vm != vm {
                                kept.push((id, event));
                            } else if popped.len() < cap {
                                popped.push((id, event));
                            } else {
                                remaining_for_vm = true;
                                kept.push((id, event));
                            }
                        }
                        *q = kept;
                        self.has_pending.store(!q.is_empty(), Ordering::Release);
                        (popped, remaining_for_vm)
                    }
                }
            }
            Err(_) => return (Vec::new(), false),
        };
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

    /// Kills every non-detached process of this half whose VM is not `keep_vm` (`RunAsync`'s too).
    /// Detached processes (`ProcessSpec.detached = true`) are dropped from tracking without killing.
    pub fn reap(&self, keep_vm: Option<u64>) {
        self.procs.borrow_mut().retain(|_, p| {
            let keep = Some(p.vm) == keep_vm;
            if !keep && !p.detached {
                p.control.kill();
            }
            keep
        });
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
    owner: Weak<Procs>,
    get_vm: Rc<dyn Fn() -> u64>,
}

impl binding::Service for ProcessHost {
    fn run_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        spec: spec::ProcessSpec,
        done: TypedCompleter<spec::ProcessOutput>,
    ) -> JsResult<()> {
        run(spec, done, &self.owner, (self.get_vm)());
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
    let owner = Rc::downgrade(&procs);
    binding::register(ctx, obj, half, Rc::new(ProcessHost { owner, get_vm: get_vm.clone() }))?;
    method(ctx, obj, binding::KEY_SPAWN.as_str(), move |ctx, args| {
        let spec_val = arg_val(args, 0);
        spawn(ctx, &procs, get_vm(), &script_signal, get_waker, spec_val)
    });
    Ok(())
}

fn decode(ctx: &HostCtx<'_>, spec_val: Val, for_run: bool) -> JsResult<Spec> {
    let s: spec::ProcessSpec = Data::from_val(ctx, spec_val)
        .decode()
        .map_err(|e| JsError::runtime(format!("ProcessSpec: {e}")))?;
    Ok(spec_from_contract(s, for_run))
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
    spec_val: Val,
) -> JsResult<Val> {
    let spec = decode(ctx, spec_val, false)?;
    let detached = spec.detached;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let inbox = procs.inbox.clone();
    let has_pending = procs.has_pending.clone();
    let waker = get_waker();
    let control = launch(spec, move |event| {
        if let Ok(mut q) = inbox.lock() {
            q.push((id, event));
            has_pending.store(true, Ordering::Release);
        }
        if let Some(w) = &waker {
            w();
        }
    });
    let sig_fn = script_signal.val(ctx);
    let output_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let exited_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let output = JsVal::pin(ctx, output_val)
        .ok_or_else(|| JsError::runtime("Process.Spawn: failed to pin Output signal"))?;
    let exited = JsVal::pin(ctx, exited_val)
        .ok_or_else(|| JsError::runtime("Process.Spawn: failed to pin Exited signal"))?;
    procs.procs.borrow_mut().insert(
        id,
        Proc {
            vm,
            detached,
            control: control.clone(),
            output,
            exited,
            waiters: Vec::new(),
        },
    );
    let h = ctx.new_object(7);
    const KEY_ID: Key = Key::new("Id");
    const KEY_OUTPUT: Key = Key::new("Output");
    const KEY_EXITED: Key = Key::new("Exited");
    ctx.obj_set(h, KEY_ID, Val::num(id as f64));
    ctx.obj_set(h, KEY_OUTPUT, output_val);
    ctx.obj_set(h, KEY_EXITED, exited_val);
    let c = control.clone();
    method(ctx, h, "Running", move |_, _| Ok(Val::bool(c.running())));
    let c = control.clone();
    method(ctx, h, "Write", move |ctx, args| {
        let text = arg_str(ctx, args, 0)?;
        let close = arg_opt_bool(args, 1)?.unwrap_or(false);
        Ok(Val::bool(c.write(text.as_bytes(), close)))
    });
    let c = control;
    method(ctx, h, "Kill", move |_, _| {
        c.kill();
        Ok(Val::UNDEFINED)
    });
    let owner = Rc::downgrade(procs);
    async_method(ctx, h, "WaitAsync", move |_, _, done| {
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
    done: TypedCompleter<spec::ProcessOutput>,
    owner: &Weak<Procs>,
    vm: u64,
) {
    let spec = spec_from_contract(raw_spec, true);
    let detached = spec.detached;
    type RunOutput = Arc<Mutex<(String, String, Option<TypedCompleter<spec::ProcessOutput>>)>>;
    let out: RunOutput = Arc::new(Mutex::new((String::new(), String::new(), Some(done))));
    let control: Arc<Mutex<Option<Control>>> = Arc::default();
    let held = control.clone();
    let launched = launch(spec, move |event| {
        let Ok(mut o) = out.lock() else { return };
        match event {
            Event::Output { stream: 2, text } => o.1.push_str(&text),
            Event::Output { text, .. } => o.0.push_str(&text),
            Event::Exit { code, error } => {
                let (timed_out, _) =
                    stopped(held.lock().ok().as_ref().and_then(|c| c.as_ref()));
                let (stdout, stderr) = (std::mem::take(&mut o.0), std::mem::take(&mut o.1));
                if let Some(done) = o.2.take() {
                    done.resolve(spec::ProcessOutput {
                        ok: code == Some(0) && error.is_empty(),
                        code,
                        stdout,
                        stderr,
                        error: (!error.is_empty()).then_some(error),
                        timed_out,
                    });
                }
            }
        }
    });
    if let Ok(mut c) = control.lock() {
        *c = Some(launched.clone());
    }
    if let Some(procs) = owner.upgrade() {
        let mut runs = procs.runs.borrow_mut();
        runs.retain(|(_, _, c)| c.running());
        runs.push((vm, detached, launched));
    }
}
