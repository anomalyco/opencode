//! PsychoScript (JS) `Process` service (`Process.Spawn`, `Process.RunAsync`) built over [`super`] supervision.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{Completer, Data, Host, JsError, JsFn, JsObj, JsResult, JsVal};

use super::{Control, Encoding, End, Event, Spec, launch};
use crate::js::{
    arg_opt_bool, arg_str, arg_u64, arg_val, bind_async_method, call_fn_val, map, method,
};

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
    runs: RefCell<Vec<(u64, bool, Control)>>,
}

impl Procs {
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
        let events = match self.inbox.lock() {
            Ok(mut q) if !q.is_empty() => std::mem::take(&mut *q),
            _ => return Vec::new(),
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
        out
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

/// Populates the `Process` service object (`Spawn` and `RunAsync`).
pub fn build(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    procs: Rc<Procs>,
    get_vm: impl Fn() -> u64 + 'static,
    script_signal: JsFn,
    asyncs_obj: JsObj,
    get_waker: fn() -> Option<rune::Waker>,
) -> JsResult<()> {
    let wait_async = asyncs_obj.clone();
    method(ctx, obj, "Spawn", move |ctx, args| {
        let spec_val = arg_val(args, 0);
        spawn(
            ctx,
            &procs,
            get_vm(),
            &script_signal,
            &wait_async,
            get_waker,
            spec_val,
        )
    });
    let run_fn = asyncs_obj
        .get(ctx, "Process.RunAsync")
        .ok_or_else(|| JsError::missing("Process.RunAsync not registered"))?;
    let k_run = ctx.key("RunAsync");
    ctx.obj_set(obj, k_run, run_fn);
    Ok(())
}

/// Registers `Process.RunAsync` and `Process.WaitAsync` on `obj` with the VM's [`Host`].
pub fn asyncs(
    host: &mut Host<'_>,
    obj: Val,
    procs: &Rc<Procs>,
    get_vm: fn(&HostCtx<'_>) -> Option<u64>,
) -> JsResult<()> {
    let owner = Rc::downgrade(procs);
    let run_fn = host.async_function("Process.RunAsync", move |ctx, args, done| {
        run(ctx, &args, done, &owner, get_vm)
    })?;
    let owner = Rc::downgrade(procs);
    let wait_fn = host.async_function("ProcessHandle.WaitAsync", move |_ctx, args, done| {
        let id = arg_u64(&args, 0)?;
        // A process that already exited drops done, which resolves the Promise with null.
        if let Some(h) = owner.upgrade()
            && let Some(p) = h.procs.borrow_mut().get_mut(&id)
        {
            p.waiters.push(done);
        }
        Ok(())
    })?;
    let ctx = host.ctx();
    let k_run = ctx.key("Process.RunAsync");
    let k_wait = ctx.key("Process.WaitAsync");
    ctx.obj_set(obj, k_run, run_fn);
    ctx.obj_set(obj, k_wait, wait_fn);
    Ok(())
}

fn decode(ctx: &HostCtx<'_>, spec_val: Val, for_run: bool) -> JsResult<Spec> {
    let s: spec::ProcessSpec = Data::from_val(ctx, spec_val)
        .decode()
        .map_err(|e| JsError::runtime(format!("ProcessSpec: {e}")))?;
    let detached = s.detached.unwrap_or(false);
    Ok(Spec {
        program: s.program,
        args: s.args.unwrap_or_default(),
        env: s.env.unwrap_or_default().into_iter().collect(),
        cwd: s.cwd.unwrap_or_default(),
        stdin: s.stdin.unwrap_or_default().into_bytes(),
        keep_stdin: s.keep_stdin.unwrap_or(false),
        timeout: s.timeout.filter(|t| *t > 0.0).map(Duration::from_secs_f64),
        encoding: s.encoding.map(|e| match e {
            spec::TextEncoding::Utf16le => Encoding::Utf16Le,
            _ => Encoding::Utf8,
        }),
        stderr_file: s.stderr_file.unwrap_or(false),
        detached,
        capture_output: for_run || !detached,
    })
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
    asyncs_obj: &JsObj,
    get_waker: fn() -> Option<rune::Waker>,
    spec_val: Val,
) -> JsResult<Val> {
    let spec = decode(ctx, spec_val, false)?;
    let detached = spec.detached;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let inbox = procs.inbox.clone();
    let waker = get_waker();
    let control = launch(spec, move |event| {
        if let Ok(mut q) = inbox.lock() {
            q.push((id, event));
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
    let (k_id, k_out, k_exit) = (ctx.key("Id"), ctx.key("Output"), ctx.key("Exited"));
    ctx.obj_set(h, k_id, Val::num(id as f64));
    ctx.obj_set(h, k_out, output_val);
    ctx.obj_set(h, k_exit, exited_val);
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
    let wait_fn = asyncs_obj
        .get(ctx, "Process.WaitAsync")
        .ok_or_else(|| JsError::missing("Process.WaitAsync not registered"))?;
    bind_async_method(ctx, h, "WaitAsync", wait_fn, &[Val::num(id as f64)])?;
    Ok(h)
}

/// `Process.RunAsync(spec)`: runs to the end, then resolves with a `ProcessOutput`.
fn run(
    ctx: &mut HostCtx<'_>,
    args: &[Val],
    done: Completer,
    owner: &Weak<Procs>,
    get_vm: fn(&HostCtx<'_>) -> Option<u64>,
) -> JsResult<()> {
    let spec_val = arg_val(args, 0);
    let spec = decode(ctx, spec_val, true)?;
    let detached = spec.detached;
    let out: Arc<Mutex<(String, String, Option<Completer>)>> =
        Arc::new(Mutex::new((String::new(), String::new(), Some(done))));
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
                    done.complete(map([
                        ("ok", Data::Bool(code == Some(0) && error.is_empty())),
                        ("code", code.map_or(Data::Nil, Data::Integer)),
                        ("stdout", Data::String(stdout)),
                        ("stderr", Data::String(stderr)),
                        (
                            "error",
                            if error.is_empty() {
                                Data::Nil
                            } else {
                                Data::String(error)
                            },
                        ),
                        ("timedOut", Data::Bool(timed_out)),
                    ]));
                }
            }
        }
    });
    if let Ok(mut c) = control.lock() {
        *c = Some(launched.clone());
    }
    if let (Some(procs), Some(vm)) = (owner.upgrade(), get_vm(ctx)) {
        let mut runs = procs.runs.borrow_mut();
        runs.retain(|(_, _, c)| c.running());
        runs.push((vm, detached, launched));
    }
    Ok(())
}
