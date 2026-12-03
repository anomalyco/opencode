//! Running pinned JS functions ([`JsFn`]) held by the host: rendering surfaces, spawning tasks,
//! and evaluating synchronous queries under the same watchdog, metrics, and error handling.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use rune::{El, Tx};

use crate::bridge::{HostCtx, Val};
use crate::card::{error_card, row_error};
use crate::handle::{JsFn, JsObj};
use crate::script::{Inner, LogLevel, Reload};
use crate::sources::{Compiled, Sources};
use crate::ui::props;
use crate::ui::rows::Spec;
use crate::ui::view::{mix, mix_salt};
use crate::ui::{Callback, Env, attach, top, unwrap_handle, with_frame};
use crate::vm::{Vm, export_fn_in_ctx};
use crate::{Data, ErrorKind, Script, ScriptError};

impl Script {
    /// Monotonic version bumped whenever script code runs or reloads.
    pub fn version(&self) -> u64 {
        self.inner.version.get()
    }

    /// Process-unique id of the running VM, or `None` if stopped.
    pub fn vm_id(&self) -> Option<u64> {
        self.inner.vm().map(|vm| vm.id)
    }

    /// Whether this VM's session is currently borrowed on the active call stack (re-entry guard).
    pub fn is_entered(&self) -> bool {
        self.inner
            .vm()
            .is_some_and(|vm| vm.session.try_borrow_mut().is_err())
    }

    /// The exports object returned by the entry module.
    pub fn module(&self) -> Option<JsObj> {
        self.inner.vm().and_then(|vm| vm.module_obj())
    }

    /// Renders `f(view, ...args)`, memoized as `id` on `version`. Shows an error card on failure.
    pub fn render_fn<S: 'static>(
        &self,
        id: &str,
        version: u64,
        dark: bool,
        f: &JsFn,
        args: &[Data],
    ) -> El {
        let owned = args.to_vec();
        self.render_fn_with::<S>(id, version, dark, f, move |ctx| {
            owned.iter().map(|a| a.to_val(ctx)).collect()
        })
    }

    /// Renders `f(view, ...args)` with custom zero-copy JS argument construction, memoized by `(id, version)`.
    pub fn render_fn_with<S: 'static>(
        &self,
        id: &str,
        version: u64,
        dark: bool,
        f: &JsFn,
        build_args: impl Fn(&mut HostCtx<'_>) -> Vec<Val> + 'static,
    ) -> El {
        let i = &self.inner;
        i.dark.set(dark);
        let surface: Rc<str> = Rc::from(id);
        let id = format!("{}{id}", i.prefix);
        let salt = mix_salt(i.salt.get(), dark, i.effective_reduced_motion());
        let build_args = Rc::new(build_args);
        rune::memo::memo_with_hash(id.clone(), mix(version, salt), || {
            let b = build_args.clone();
            i.render_with::<S>(surface, dark, f, move |ctx| b(ctx)).key(id)
        })
    }

    /// Renders `f(view, ...args)` uncached, returning `Result<El, ScriptError>`.
    pub fn try_render_fn<S: 'static>(
        &self,
        dark: bool,
        f: &JsFn,
        args: &[Data],
    ) -> Result<El, ScriptError> {
        let owned = args.to_vec();
        self.try_render_fn_with::<S>(dark, f, move |ctx| {
            owned.iter().map(|a| a.to_val(ctx)).collect()
        })
    }

    /// Renders `f(view, ...args)` uncached with custom zero-copy JS argument construction.
    pub fn try_render_fn_with<S: 'static>(
        &self,
        dark: bool,
        f: &JsFn,
        build_args: impl FnOnce(&mut HostCtx<'_>) -> Vec<Val> + 'static,
    ) -> Result<El, ScriptError> {
        let i = &self.inner;
        i.dark.set(dark);
        i.try_render_with::<S>(Rc::from("fn"), dark, f, build_args)
    }

    /// Runs `f(...args)` as a task (async-safe, errors logged, drains microtasks & defers).
    pub fn spawn_fn(
        &self,
        f: &JsFn,
        args: &[Data],
        tx: Option<&mut Tx>,
    ) -> Result<(), ScriptError> {
        let owned = args.to_vec();
        self.spawn_fn_with(
            f,
            move |ctx| owned.iter().map(|a| a.to_val(ctx)).collect(),
            tx,
        )
    }

    /// Runs `f(...args)` as a task with custom zero-copy JS argument construction.
    pub fn spawn_fn_with(
        &self,
        f: &JsFn,
        build_args: impl FnOnce(&mut HostCtx<'_>) -> Vec<Val> + 'static,
        tx: Option<&mut Tx>,
    ) -> Result<(), ScriptError> {
        let handle = f.handle();
        let vm_id = f.vm_id();
        let ran = self.inner.enter(tx, |vm, session| {
            if vm.id != vm_id {
                return Err(ScriptError::new(
                    ErrorKind::Missing,
                    "function belongs to a previous VM",
                ));
            }
            let run_task = vm.run_task;
            session
                .with_ctx(move |ctx| {
                    let js_args = build_args(ctx);
                    let fn_val = ctx.get_fn(handle);
                    Vm::spawn_task_in_ctx(ctx, run_task, fn_val, &js_args)
                })
                .map_err(ScriptError::from)?
        });
        ran.unwrap_or_else(|| Err(self.inner.not_running()))
    }

    /// Evaluates `f(...args)` synchronously without bumping script version, returning [`Data`].
    pub fn eval_fn(&self, f: &JsFn, args: &[Data]) -> Result<Data, ScriptError> {
        let owned = args.to_vec();
        self.eval_fn_with(
            f,
            move |ctx| owned.iter().map(|a| a.to_val(ctx)).collect(),
            |ctx, val| Data::from_val(ctx, val),
        )
    }

    /// Evaluates `f(...args)` synchronously with custom zero-copy argument builder and result reader.
    pub fn eval_fn_with<R: 'static>(
        &self,
        f: &JsFn,
        build_args: impl FnOnce(&mut HostCtx<'_>) -> Vec<Val> + 'static,
        read_out: impl FnOnce(&mut HostCtx<'_>, Val) -> R + 'static,
    ) -> Result<R, ScriptError> {
        let Some(vm) = self.inner.vm() else {
            return Err(self.inner.not_running());
        };
        if vm.id != f.vm_id() {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                "function belongs to a previous VM",
            ));
        }
        let handle = f.handle();
        let Some(out) = self.inner.try_timed(&vm, |_, session| -> Result<R, ScriptError> {
            session
                .with_ctx(move |ctx| -> Result<R, ScriptError> {
                    let js_args = build_args(ctx);
                    let func = ctx.get_fn(handle);
                    let val = ctx
                        .call_fn_val(func, Val::UNDEFINED, &js_args)
                        .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
                    Ok(read_out(ctx, val))
                })
                .map_err(ScriptError::from)?
        }) else {
            return Err(ScriptError::new(
                ErrorKind::Runtime,
                "cannot re-enter active plugin VM synchronously",
            ));
        };
        self.inner.note_schedule(&vm);
        out.inspect_err(|e| self.inner.log(LogLevel::Error, &e.message))
    }

    /// Pre-builds a spare VM base ahead of an upcoming hot reload.
    pub fn prewarm(&self) {
        self.inner.prewarm();
    }

    /// Reloads using `Compiled` sources validated off the UI thread.
    pub fn reload_compiled(
        &self,
        sources: Sources,
        compiled: Compiled,
        compile: Duration,
    ) -> Result<Reload, ScriptError> {
        let mut report = self
            .inner
            .swap(compiled)
            .inspect_err(|e| self.inner.log(LogLevel::Error, &e.message))?;
        report.compile = compile;
        *self.inner.sources.borrow_mut() = sources;
        self.inner.note_reload(report);
        Ok(report)
    }
}

impl Inner {
    pub(crate) fn not_running(&self) -> ScriptError {
        self.failed
            .borrow()
            .clone()
            .unwrap_or_else(|| ScriptError::new(ErrorKind::Missing, "not running"))
    }

    pub(crate) fn around_write<S: 'static>(
        &self,
        s: &mut S,
        tx: Option<&mut Tx>,
        f: impl FnOnce(Option<&mut Tx>),
    ) {
        let Some(hook) = self.options.around.clone() else {
            return f(tx);
        };
        let mut f = Some(f);
        hook(s, tx, &mut |tx| {
            if let Some(f) = f.take() {
                f(tx);
            }
        });
    }

    pub(crate) fn around_read<S: 'static, R>(&self, s: &S, f: impl FnOnce() -> R) -> Option<R> {
        let Some(hook) = self.options.around_read.clone() else {
            return Some(f());
        };
        let (mut f, mut out) = (Some(f), None);
        hook(s, &mut || {
            if let Some(f) = f.take() {
                out = Some(f());
            }
        });
        out
    }

    fn render_with<S: 'static>(
        &self,
        surface: Rc<str>,
        dark: bool,
        f: &JsFn,
        build_args: impl FnOnce(&mut HostCtx<'_>) -> Vec<Val> + 'static,
    ) -> El {
        self.try_render_with::<S>(surface, dark, f, build_args)
            .unwrap_or_else(|err| {
                let palette = self.palette.borrow().clone();
                error_card(&err.message, &palette, dark, attach::<S>(), self.weak.clone())
            })
    }

    fn try_render_with<S: 'static>(
        &self,
        surface: Rc<str>,
        dark: bool,
        f: &JsFn,
        build_args: impl FnOnce(&mut HostCtx<'_>) -> Vec<Val> + 'static,
    ) -> Result<El, ScriptError> {
        if let Some(err) = self.failed.borrow().as_ref() {
            return Err(err.clone());
        }
        let Some(vm) = self.vm() else {
            return Err(ScriptError::new(ErrorKind::Missing, "the script isn't running"));
        };
        if vm.id != f.vm_id() {
            return Err(ScriptError::new(
                ErrorKind::Missing,
                "function belongs to a previous VM",
            ));
        }
        let reduced_motion = self.effective_reduced_motion();
        let env = self.env(&vm, surface, dark, reduced_motion);
        let handle = f.handle();
        let built = with_frame(attach::<S>(), env.clone(), || {
            self.timed(&vm, |vm, session| -> Result<El, ScriptError> {
                let view_handle = vm.view;
                let keys = vm.keys.clone();
                session
                    .with_ctx(move |ctx| -> Result<El, ScriptError> {
                        let view_val = ctx.get_val(view_handle);
                        ctx.obj_set(view_val, keys.dark, Val::bool(dark));
                        ctx.obj_set(view_val, keys.reduced_motion, Val::bool(reduced_motion));
                        let extra = build_args(ctx);
                        let mut call_args = Vec::with_capacity(1 + extra.len());
                        call_args.push(view_val);
                        call_args.extend(extra);
                        let func = ctx.get_fn(handle);
                        let out = ctx
                            .call_fn_val(func, Val::UNDEFINED, &call_args)
                            .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
                        take_root(ctx, &keys, out)
                    })
                    .map_err(ScriptError::from)?
            })
        });
        let mut m = self.metrics.get();
        m.renders += 1;
        self.metrics.set(m);
        self.gc_step(&vm);
        self.note_schedule(&vm);
        if env.memo_failed.get() {
            self.salt.set(self.salt.get().wrapping_add(1));
        }
        built.inspect_err(|err| {
            self.log(LogLevel::Error, &err.message);
            self.salt.set(self.salt.get().wrapping_add(1));
        })
    }

    /// Calls `renderRow(i)` with 0-based index `i`.
    pub(crate) fn row<S: 'static>(&self, spec: &Spec, i: usize) -> El {
        let Some(vm) = self.vm().filter(|vm| vm.id == spec.render.vm) else {
            return rune::el();
        };
        let env = self.env(&vm, spec.id.clone(), spec.dark, spec.reduced_motion);
        let f_handle = spec.render.func;
        let dark = spec.dark;
        let reduced_motion = spec.reduced_motion;
        let built = with_frame(attach::<S>(), env.clone(), || {
            self.timed(&vm, |vm, session| -> Result<El, ScriptError> {
                let view_handle = vm.view;
                let keys = vm.keys.clone();
                session
                    .with_ctx(move |ctx| -> Result<El, ScriptError> {
                        let view_val = ctx.get_val(view_handle);
                        ctx.obj_set(view_val, keys.dark, Val::bool(dark));
                        ctx.obj_set(view_val, keys.reduced_motion, Val::bool(reduced_motion));
                        let func = ctx.get_fn(f_handle);
                        let out = ctx
                            .call_fn_val(func, Val::UNDEFINED, &[Val::from(i)])
                            .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
                        take_root(ctx, &keys, out)
                    })
                    .map_err(ScriptError::from)?
            })
        });
        let mut m = self.metrics.get();
        m.rows += 1;
        self.metrics.set(m);
        if m.rows.is_multiple_of(8) {
            self.gc_step(&vm);
        }
        self.note_schedule(&vm);
        if env.memo_failed.get() {
            self.salt.set(self.salt.get().wrapping_add(1));
        }
        built.unwrap_or_else(|err| {
            self.log(LogLevel::Error, &err.message);
            row_error(&err.message)
        })
    }

    /// Calls `rowKey(idx)` for `start..end` in a single timed VM entry so scrolling amortizes
    /// watchdog and pin-collection overhead across a batch of rows.
    pub(crate) fn row_keys_batch(&self, cb: &Callback, start: usize, end: usize) -> Vec<String> {
        let len = end.saturating_sub(start);
        let Some(vm) = self.vm().filter(|vm| vm.id == cb.vm) else {
            return (start..end).map(|idx| idx.to_string()).collect();
        };
        let f_handle = cb.func;
        self.timed(&vm, |_, session| {
            session
                .with_ctx(move |ctx| {
                    let func = ctx.get_fn(f_handle);
                    let mut out = Vec::with_capacity(len);
                    for idx in start..end {
                        match ctx.call_fn_val(func, Val::UNDEFINED, &[Val::from(idx)]) {
                            Ok(v) => {
                                let key = if let Some(s) = ctx.to_string_lossy(v) {
                                    s
                                } else if let Some(n) = v.as_f64() {
                                    props::format_num(n)
                                } else {
                                    idx.to_string()
                                };
                                out.push(key);
                            }
                            Err(_) => {
                                out.push(idx.to_string());
                            }
                        }
                    }
                    out
                })
                .unwrap_or_else(|_| (start..end).map(|idx| idx.to_string()).collect())
        })
    }

    pub(crate) fn env(&self, vm: &Vm, surface: Rc<str>, dark: bool, reduced_motion: bool) -> Rc<Env> {
        Rc::new(Env {
            script: self.weak.clone(),
            vm: vm.id,
            render: crate::ui::next_render(),
            salt: self.salt.get(),
            version: self.version.get(),
            dark,
            reduced_motion,
            memo_failed: Cell::new(false),
            palette: self.palette.borrow().clone(),
            shadows: self.shadows.borrow().clone(),
            text: self.options.text,
            weights: self.options.weights,
            garbage: Rc::downgrade(&vm.garbage),
            prefix: self.prefix.clone(),
            surface,
            list_seq: Cell::new(0),
            each_seq: Cell::new(0),
            nodes: self.nodes.clone(),
            warned: self.warned.clone(),
            keys: vm.keys.clone(),
            colors: RefCell::new(Vec::new()),
            templates: vm.templates.clone(),
            recording: RefCell::new(None),
        })
    }

    pub(crate) fn render<S: 'static>(&self, name: &str, dark: bool, reduced_motion: bool) -> El {
        let attach = attach::<S>();
        let palette = self.palette.borrow().clone();
        let card = |message: &str| error_card(message, &palette, dark, attach, self.weak.clone());
        if let Some(err) = self.failed.borrow().as_ref() {
            return card(&err.message);
        }
        let Some(vm) = self.vm() else {
            return card("the script isn't running");
        };
        let env = self.env(&vm, Rc::from(name), dark, reduced_motion);
        let name_owned = name.to_owned();
        let entry_path = self.sources.borrow().entry_path().to_owned();
        let built = with_frame(attach, env.clone(), || {
            self.timed(&vm, |vm, session| -> Result<El, ScriptError> {
                let module = vm.module_handle();
                let view_handle = vm.view;
                let keys = vm.keys.clone();
                session
                    .with_ctx(move |ctx| -> Result<El, ScriptError> {
                        let render = export_fn_in_ctx(ctx, module, &name_owned).ok_or_else(|| {
                            ScriptError::new(
                                ErrorKind::Missing,
                                format!("{entry_path} exports no {name_owned} function"),
                            )
                        })?;
                        let view_val = ctx.get_val(view_handle);
                        ctx.obj_set(view_val, keys.dark, Val::bool(dark));
                        ctx.obj_set(view_val, keys.reduced_motion, Val::bool(reduced_motion));
                        let out = ctx
                            .call_fn_val(render, Val::UNDEFINED, &[view_val])
                            .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
                        take_root(ctx, &keys, out)
                    })
                    .map_err(ScriptError::from)?
            })
        });
        let mut m = self.metrics.get();
        m.renders += 1;
        self.metrics.set(m);
        self.gc_step(&vm);
        self.note_schedule(&vm);
        if env.memo_failed.get() {
            self.salt.set(self.salt.get().wrapping_add(1));
        }
        match built {
            Ok(el) => el,
            Err(err) => {
                self.log(LogLevel::Error, &err.message);
                self.salt.set(self.salt.get().wrapping_add(1));
                card(&err.message)
            }
        }
    }
}

pub(crate) fn take_root(
    ctx: &HostCtx<'_>,
    keys: &props::PropKeys,
    out: Val,
) -> Result<El, ScriptError> {
    if out.is_nullish() {
        return Ok(rune::el());
    }
    if let Some(handle) = unwrap_handle(ctx, keys.el_handle, out) {
        return top(|f| f.take(handle))
            .unwrap_or_else(|| Err("no render in progress".into()))
            .map_err(|msg| ScriptError::new(ErrorKind::Runtime, msg));
    }
    Err(ScriptError::new(
        ErrorKind::Runtime,
        format!("a render function must return a ui node, not a {}", ctx.type_name(out)),
    ))
}