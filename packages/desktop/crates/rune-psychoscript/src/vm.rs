//! One PsychoScript VM: sandboxed globals (`task`, `console`, `require`), `@rune/ui`,
//! `@rune/signal`, host bindings, and the loaded entry module.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use psychoscript::{Clock, Limits};
use rustc_hash::FxHashMap;

use crate::bridge::{FnHandle, HostCtx, Session, Val, ValHandle};
use crate::error::{JsError, JsResult};
use crate::handle::{GarbageQueue, JsFn, JsObj, PinOwner};
use crate::require::ModuleLoader;
use crate::sources::Compiled;
use crate::task::{self, Sched};
use crate::ui::host::{HostNode, install_host_nodes};
use crate::ui::nodes::install_builtins;
use crate::ui::props::PropKeys;
use crate::ui::view::{view_handler, view_memo};
use crate::workers::Shared;
use crate::{Completer, Data, ErrorKind, LogLevel, ScriptError};

const PRELUDE: &str = include_str!("prelude.js");

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn prelude_module() -> Result<&'static psychoscript::CompiledModule, ScriptError> {
    static COMPILED: OnceLock<Result<psychoscript::CompiledModule, String>> = OnceLock::new();
    match COMPILED.get_or_init(|| {
        psychoscript::Runtime::make()
            .compile_module(PRELUDE, "=rune-psychoscript")
            .map_err(|d| d.message_lossy())
    }) {
        Ok(m) => Ok(m),
        Err(msg) => Err(ScriptError::new(ErrorKind::Runtime, msg.clone())),
    }
}

pub(crate) struct Vm {
    pub(crate) session: RefCell<Session>,
    pub(crate) id: u64,
    pub(crate) module: RefCell<Option<ValHandle>>,
    pub(crate) view: ValHandle,
    pub(crate) keys: Rc<PropKeys>,
    pub(crate) garbage: GarbageQueue,
    pub(crate) templates: Rc<RefCell<crate::ui::Templates>>,
    signals: Rc<RefCell<FxHashMap<String, FnHandle>>>,
    pub(crate) run_task: FnHandle,
}

/// Host registration context passed to [`ScriptOptions::setup`](crate::ScriptOptions::setup).
pub struct Host<'a> {
    ctx: HostCtx<'a>,
    shared: &'a Arc<Shared>,
    modules: &'a Rc<RefCell<FxHashMap<String, ValHandle>>>,
    signals: &'a Rc<RefCell<FxHashMap<String, FnHandle>>>,
    prelude_signal: FnHandle,
    prelude_script_signal: FnHandle,
    prelude_async: FnHandle,
}

impl<'a> Host<'a> {
    /// Borrows the live [`HostCtx`] for building JS objects, functions, and reading values.
    pub fn ctx(&mut self) -> &mut HostCtx<'a> {
        &mut self.ctx
    }

    /// Registers a module so `require(name)` returns `value` (e.g. `"@app/plugin"`, `"@app/sessions"`).
    pub fn register_module(&mut self, name: &str, value: Val) {
        let handle = self.ctx.pin_val(value);
        if let Some(old) = self.modules.borrow_mut().insert(name.to_owned(), handle) {
            self.ctx.unpin_val(old);
        }
    }

    /// Returns a previously registered module's value (e.g. `"@rune/ui"`).
    pub fn get_module(&self, name: &str) -> Option<Val> {
        let h = self.modules.borrow().get(name).copied()?;
        Some(self.ctx.get_val(h))
    }

    /// Sets a global variable in this VM.
    pub fn global(&mut self, name: &str, value: Val) {
        self.ctx.set_global(name, value);
    }

    /// Creates a host `Signal` (`Connect`, `Once`, `Wait`) fired via [`Script::fire`](crate::Script::fire).
    pub fn signal(&mut self, name: &str) -> JsResult<Val> {
        let f = self.ctx.get_fn(self.prelude_signal);
        let pair = self
            .ctx
            .call_fn_val(f, Val::UNDEFINED, &[])
            .map_err(|e| JsError::runtime(self.ctx.format_val(e)))?;
        let sig_k = self.ctx.key("signal");
        let fire_k = self.ctx.key("fire");
        let sig = self
            .ctx
            .obj_get(pair, sig_k)
            .ok_or_else(|| JsError::runtime("prelude signal missing"))?;
        let fire_val = self
            .ctx
            .obj_get(pair, fire_k)
            .ok_or_else(|| JsError::runtime("prelude signal fire missing"))?;
        let fire = self
            .ctx
            .pin_fn(fire_val)
            .ok_or_else(|| JsError::runtime("prelude signal fire not callable"))?;
        if let Some(old) = self.signals.borrow_mut().insert(name.to_owned(), fire) {
            self.ctx.unpin_fn(old);
        }
        Ok(sig)
    }

    /// Returns the `scriptSignal()` constructor function (`require("@rune/signal").new`).
    pub fn script_signal(&self) -> Val {
        self.ctx.get_fn(self.prelude_script_signal)
    }

    /// Creates a JS function returning a native `Promise` settled when `start` finishes its [`Completer`].
    pub fn async_function(
        &mut self,
        name: &str,
        start: impl Fn(&mut HostCtx<'_>, Vec<Val>, Completer) -> JsResult<()> + 'static,
    ) -> JsResult<Val> {
        let shared = self.shared.clone();
        let submit = self.ctx.new_local_fn(name, move |ctx, args| {
            let Some(resolve) = ctx.pin_fn(args.get(0)) else {
                return Err(ctx.type_error("async submit missing resolve"));
            };
            let Some(reject) = ctx.pin_fn(args.get(1)) else {
                ctx.unpin_fn(resolve);
                return Err(ctx.type_error("async submit missing reject"));
            };
            let arr = args.get(2);
            let len = ctx.array_len(arr).unwrap_or(0);
            let mut user_args = Vec::with_capacity(len);
            for i in 0..len {
                user_args.push(ctx.array_get(arr, i).unwrap_or(Val::UNDEFINED));
            }
            let done = shared.job();
            let job_id = done.id;
            ctx.with_user_data_mut::<Sched, _>(|s| s.register_job(job_id, resolve, reject));
            if let Err(err) = start(ctx, user_args, done) {
                if let Some(Some((r, j))) =
                    ctx.with_user_data_mut::<Sched, _>(|s| s.cancel_job(job_id))
                {
                    ctx.unpin_fn(r);
                    ctx.unpin_fn(j);
                }
                return Err(err.to_val(ctx));
            }
            Ok(Val::UNDEFINED)
        });
        let name_val = self.ctx.new_str(name);
        let async_fn = self.ctx.get_fn(self.prelude_async);
        let wrapped = self
            .ctx
            .call_fn_val(async_fn, Val::UNDEFINED, &[submit, name_val])
            .map_err(|e| JsError::runtime(self.ctx.format_val(e)))?;
        Ok(wrapped)
    }
}

pub(crate) struct Setup {
    pub(crate) shared: Arc<Shared>,
    pub(crate) memory_limit: usize,
    pub(crate) slice_ms: u64,
    pub(crate) nodes: Rc<[HostNode]>,
    pub(crate) host: Option<Rc<crate::options::SetupFn>>,
    pub(crate) log: Rc<dyn Fn(LogLevel, String)>,
}

/// Prewarmed VM state before script files are loaded (reusable across hot reloads).
pub(crate) struct Base {
    session: Session,
    id: u64,
    view: ValHandle,
    keys: Rc<PropKeys>,
    garbage: GarbageQueue,
    modules: Rc<RefCell<FxHashMap<String, ValHandle>>>,
    signals: Rc<RefCell<FxHashMap<String, FnHandle>>>,
    run_task: FnHandle,
}

impl Base {
    pub(crate) fn new(setup: Setup) -> Result<Base, ScriptError> {
        let mut session = Session::start(Limits {
            clock: Clock::ThreadCpu,
            max_heap_bytes: Some(setup.memory_limit.max(1) as u64),
            slice_ms: Some(setup.slice_ms.max(1)),
            ..Default::default()
        })
        .map_err(ScriptError::from)?;

        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let garbage: GarbageQueue = Rc::default();
        session.set_user_data(PinOwner {
            vm_id: id,
            garbage: Rc::downgrade(&garbage),
        });
        session.set_user_data(Sched::new(setup.shared.clone(), 0.0));

        let prelude_mod = prelude_module()?;
        let modules: Rc<RefCell<FxHashMap<String, ValHandle>>> = Rc::default();
        let signals: Rc<RefCell<FxHashMap<String, FnHandle>>> = Rc::default();

        let modules_in = modules.clone();
        let signals_in = signals.clone();
        let shared = setup.shared;
        let nodes = setup.nodes;
        let host_setup = setup.host;
        let log_fn = setup.log;

        let (keys, view, run_task) = session
            .with_ctx(move |ctx| -> Result<(Rc<PropKeys>, ValHandle, FnHandle), ScriptError> {
                let keys = Rc::new(PropKeys::new(ctx));
                let prelude_factory = ctx
                    .eval_compiled(prelude_mod)
                    .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
                let bridge = task::build_host_bridge(ctx, log_fn);
                let prelude = ctx
                    .call_fn_val(prelude_factory, Val::UNDEFINED, &[bridge])
                    .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;

                let get = |ctx: &mut HostCtx<'_>, k: &str| {
                    let key = ctx.key(k);
                    ctx.obj_get(prelude, key).unwrap_or(Val::UNDEFINED)
                };
                let task_val = get(ctx, "task");
                let console_val = get(ctx, "console");
                let sig_val = get(ctx, "signal");
                let script_sig_val = get(ctx, "scriptSignal");
                let async_val = get(ctx, "asyncFn");
                let run_task_val = get(ctx, "runTask");

                let sig_fn = ctx
                    .pin_fn(sig_val)
                    .ok_or_else(|| ScriptError::new(ErrorKind::Runtime, "prelude.signal missing"))?;
                let script_sig_fn = ctx.pin_fn(script_sig_val).ok_or_else(|| {
                    ScriptError::new(ErrorKind::Runtime, "prelude.scriptSignal missing")
                })?;
                let async_fn = ctx
                    .pin_fn(async_val)
                    .ok_or_else(|| ScriptError::new(ErrorKind::Runtime, "prelude.asyncFn missing"))?;
                let run_task_fn = ctx.pin_fn(run_task_val).ok_or_else(|| {
                    ScriptError::new(ErrorKind::Runtime, "prelude.runTask missing")
                })?;

                ctx.set_global("task", task_val);
                ctx.set_global("console", console_val);

                let signal_mod = ctx.new_object(1);
                let k_new = ctx.key("new");
                let ssf = ctx.get_fn(script_sig_fn);
                ctx.obj_push_new(signal_mod, k_new, ssf);

                let ui_mod = ctx.new_object(16 + nodes.len());
                install_builtins(ctx, ui_mod);
                install_host_nodes(ctx, ui_mod, &nodes);

                let view_obj = ctx.new_object(4);
                let memo_fn = ctx.new_local_fn("Memo", view_memo);
                let handler_fn = ctx.new_local_fn("Handler", view_handler);
                let k_memo = ctx.key("Memo");
                let k_handler = ctx.key("Handler");
                ctx.obj_push_new(view_obj, k_memo, memo_fn);
                ctx.obj_push_new(view_obj, k_handler, handler_fn);
                ctx.obj_push_new(view_obj, keys.dark, Val::bool(false));
                ctx.obj_push_new(view_obj, keys.reduced_motion, Val::bool(false));

                {
                    let mut m = modules_in.borrow_mut();
                    m.insert("@rune/signal".to_owned(), ctx.pin_val(signal_mod));
                    m.insert("@rune/ui".to_owned(), ctx.pin_val(ui_mod));
                }

                let view = ctx.pin_val(view_obj);

                if let Some(host_setup) = host_setup {
                    let mut host = Host {
                        ctx: ctx.reborrow(),
                        shared: &shared,
                        modules: &modules_in,
                        signals: &signals_in,
                        prelude_signal: sig_fn,
                        prelude_script_signal: script_sig_fn,
                        prelude_async: async_fn,
                    };
                    host_setup(&mut host)?;
                }

                Ok((keys, view, run_task_fn))
            })
            .map_err(ScriptError::from)??;

        Ok(Base {
            session,
            id,
            view,
            keys,
            garbage,
            modules,
            signals,
            run_task,
        })
    }
}

impl Vm {
    pub(crate) fn new(
        base: Base,
        compiled: &Rc<Compiled>,
        clock: f64,
    ) -> Result<(Vm, Rc<ModuleLoader>), ScriptError> {
        let Base {
            mut session,
            id,
            view,
            keys,
            garbage,
            modules,
            signals,
            run_task,
        } = base;
        session.with_user_data_mut::<Sched, _>(|s| s.set_clock(clock));
        let loader = ModuleLoader::new(compiled.clone(), modules);
        let loader_in = loader.clone();
        let entry = compiled.entry.clone();
        session
            .with_ctx(move |ctx| {
                let root_require = loader_in.make_require(ctx, entry);
                ctx.set_global("require", root_require);
            })
            .map_err(ScriptError::from)?;
        let vm = Vm {
            session: RefCell::new(session),
            id,
            module: RefCell::new(None),
            view,
            keys,
            garbage,
            templates: Rc::default(),
            signals,
            run_task,
        };
        Ok((vm, loader))
    }

    /// Accepts what `init.js` returned (inside an active `HostCtx`): an exports object or a single `render` function.
    pub(crate) fn set_module_in_ctx(&self, ctx: &mut HostCtx<'_>, val: Val) -> Result<ValHandle, ScriptError> {
        let obj = if ctx.is_fn(val) {
            let o = ctx.new_object(1);
            let k = ctx.key("render");
            ctx.obj_push_new(o, k, val);
            o
        } else if ctx.is_object(val) {
            val
        } else {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                format!(
                    "the entry module must return an object of functions or a render function, not a {}",
                    ctx.type_name(val)
                ),
            ));
        };
        let handle = ctx.pin_val(obj);
        *self.module.borrow_mut() = Some(handle);
        Ok(handle)
    }

    pub(crate) fn module_handle(&self) -> Option<ValHandle> {
        *self.module.borrow()
    }

    pub(crate) fn module_obj(&self) -> Option<JsObj> {
        let handle = (*self.module.borrow())?;
        let mut session = self.session.borrow_mut();
        let pin = session
            .with_ctx(move |ctx| {
                let v = ctx.get_val(handle);
                ctx.pin_val(v)
            })
            .ok()?;
        Some(JsObj::from_pinned(pin, self.id, Rc::downgrade(&self.garbage)))
    }

    /// Releases any pinned JS slots queued by dropped `JsVal` / `JsObj` / `JsFn` / `Callback` handles.
    pub(crate) fn collect_pins(&self, session: &mut Session) {
        let slots = std::mem::take(&mut *self.garbage.borrow_mut());
        if !slots.is_empty() {
            session.unpin_slots(&slots);
        }
    }

    /// Fires host signal `name` with `args`.
    pub(crate) fn fire(&self, session: &mut Session, name: &str, args: Vec<Data>) -> Result<bool, ScriptError> {
        let Some(fire_fn) = self.signals.borrow().get(name).copied() else {
            return Ok(false);
        };
        session
            .with_ctx(move |ctx| -> Result<(), ScriptError> {
                let js_args: Vec<Val> = args.iter().map(|a| a.to_val(ctx)).collect();
                let f = ctx.get_fn(fire_fn);
                ctx.call_fn_val(f, Val::UNDEFINED, &js_args)
                    .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
                Ok(())
            })
            .map_err(ScriptError::from)??;
        Ok(true)
    }

    /// Runs `func` via `prelude.runTask(func, argsArr)` inside an active `HostCtx`.
    pub(crate) fn spawn_task_in_ctx(
        ctx: &mut HostCtx<'_>,
        run_task: FnHandle,
        func: Val,
        args: &[Val],
    ) -> Result<(), ScriptError> {
        let arr = ctx.new_array(args.len());
        for &v in args {
            ctx.array_push(arr, v);
        }
        let runner = ctx.get_fn(run_task);
        ctx.call_fn_val(runner, Val::UNDEFINED, &[func, arr])
            .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) fn pin_fn_in_ctx(&self, ctx: &mut HostCtx<'_>, v: Val) -> Option<JsFn> {
        let h = ctx.pin_fn(v)?;
        Some(JsFn::from_pinned(h, self.id, Rc::downgrade(&self.garbage)))
    }
}

pub(crate) fn export_fn_in_ctx(
    ctx: &mut HostCtx<'_>,
    module: Option<ValHandle>,
    name: &str,
) -> Option<Val> {
    let mod_val = module.map_or(Val::UNDEFINED, |h| ctx.get_val(h));
    let k = ctx.key(name);
    let v = ctx.obj_get(mod_val, k)?;
    ctx.is_fn(v).then_some(v)
}