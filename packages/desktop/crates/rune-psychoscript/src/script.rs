//! [`Script`]: one sandboxed PsychoScript VM hosted by a Rune app.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use rune::{Cx, El, Tx};
use rustc_hash::FxHashSet;

use crate::bridge::{HostCtx, Session, Val};
use crate::options::{ScriptOptions, Shadows};
use crate::scroll::{PendingScroll, ScrollState};
use crate::sources::{Compiled, Sources};
use crate::task::{self, Sched};
use crate::ui::host::HostNode;
use crate::ui::view::{mix, mix_salt};
use crate::ui::{Callback, Event, Palette};
use crate::vm::{Base, Setup, Vm, export_fn_in_ctx};
use crate::workers::Shared;
use crate::{Data, ErrorKind, ScriptError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug)]
pub struct LogLine {
    pub level: LogLevel,
    pub message: String,
}

/// Execution and profiling counters for a [`Script`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Metrics {
    pub vm_calls: u64,
    pub vm_time: Duration,
    pub renders: u64,
    pub rows: u64,
    pub reloads: u64,
    pub last_reload: Option<Reload>,
}

/// Timing breakdown of a hot reload.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reload {
    pub compile: Duration,
    pub swap: Duration,
}

/// A hosted PsychoScript VM. Keep it in window/app state and call [`Script::poll`] and [`Script::view`].
pub struct Script {
    pub(crate) inner: Rc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) weak: Weak<Inner>,
    name: Rc<str>,
    pub(crate) prefix: Rc<str>,
    pub(crate) options: ScriptOptions,
    pub(crate) palette: RefCell<Palette>,
    pub(crate) shadows: RefCell<Option<Shadows>>,
    vm: RefCell<Option<Rc<Vm>>>,
    pub(crate) sources: RefCell<Sources>,
    pub(crate) failed: RefCell<Option<ScriptError>>,
    pub(crate) version: Cell<u64>,
    pub(crate) salt: Cell<u64>,
    pub(crate) dark: Cell<bool>,
    pub(crate) reduced_motion: Cell<bool>,
    pub(crate) force_reduced_motion: Cell<bool>,
    pub(crate) clock: Cell<f64>,
    deadline: Cell<f64>,
    pub(crate) metrics: Cell<Metrics>,
    log: RefCell<VecDeque<LogLine>>,
    pub(crate) warned: Rc<RefCell<FxHashSet<String>>>,
    pub(crate) nodes: Rc<[HostNode]>,
    pub(crate) shared: Arc<Shared>,
    scroll: RefCell<ScrollState>,
    spare: RefCell<Option<Base>>,
    #[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
    pub(crate) watch: RefCell<Option<crate::watch::Watch>>,
}

impl Script {
    /// Compiles and starts `sources` with default options.
    pub fn new(name: &str, sources: Sources) -> Self {
        Script::with_options(name, sources, ScriptOptions::new())
    }

    /// Compiles and starts `sources`. On failure the script still exists and renders an error card.
    pub fn with_options(name: &str, sources: Sources, options: ScriptOptions) -> Self {
        let nodes: Rc<[HostNode]> = options.nodes.clone().into();
        let palette = options.palette.clone();
        let shadows = options.shadows.clone();
        let inner = Rc::new_cyclic(|weak| Inner {
            weak: weak.clone(),
            name: name.into(),
            prefix: format!("js:{name}:").into(),
            options,
            palette: RefCell::new(palette),
            shadows: RefCell::new(shadows),
            vm: RefCell::new(None),
            sources: RefCell::new(sources.clone()),
            failed: RefCell::new(None),
            version: Cell::new(1),
            salt: Cell::new(1),
            dark: Cell::new(true),
            reduced_motion: Cell::new(false),
            force_reduced_motion: Cell::new(false),
            clock: Cell::new(0.0),
            deadline: Cell::new(f64::INFINITY),
            metrics: Cell::new(Metrics::default()),
            log: RefCell::new(VecDeque::new()),
            warned: Rc::default(),
            nodes,
            shared: Arc::default(),
            scroll: RefCell::new(ScrollState::default()),
            spare: RefCell::new(None),
            #[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
            watch: RefCell::new(None),
        });
        let started = sources.compile().and_then(|c| inner.swap(c).map(|_| ()));
        if let Err(err) = started {
            inner.fail(err);
        }
        Script { inner }
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }

    pub fn set_waker(&self, waker: rune::Waker) {
        self.inner.shared.set_waker(waker);
    }

    /// Forces reduced motion regardless of the window's setting.
    pub fn set_reduced_motion(&self, on: bool) {
        let i = &self.inner;
        let prev = i.effective_reduced_motion();
        if i.force_reduced_motion.replace(on) != on && i.effective_reduced_motion() != prev {
            i.salt.set(i.salt.get().wrapping_add(1));
        }
    }

    pub fn reduced_motion(&self) -> bool {
        self.inner.force_reduced_motion.get()
    }

    /// Replaces the colour palette at runtime and invalidates cached memos.
    pub fn set_palette(&self, palette: Palette) {
        *self.inner.palette.borrow_mut() = palette;
        self.inner.salt.set(self.inner.salt.get().wrapping_add(1));
    }

    /// Replaces the elevation shadows resolver at runtime and invalidates cached memos.
    pub fn set_shadows(&self, shadows: Option<Shadows>) {
        *self.inner.shadows.borrow_mut() = shadows;
        self.inner.salt.set(self.inner.salt.get().wrapping_add(1));
    }

    /// Runs due async Promise completions, timers, deferred tasks, scroll events, and file-watch reloads.
    pub fn poll(&self, now: f64, tx: &mut Tx) -> bool {
        self.inner.poll(now, tx)
    }

    /// Renders the entry module's `render(view)` surface.
    pub fn view<S: 'static>(&self, cx: &Cx<S>) -> El {
        self.surface(cx, "render")
    }

    /// Renders and memoizes the entry module's `name(view)` surface.
    pub fn surface<S: 'static>(&self, cx: &Cx<S>, name: &str) -> El {
        let i = &self.inner;
        let dark = cx.system_dark();
        i.dark.set(dark);
        i.reduced_motion.set(cx.is_reduced_motion());
        let reduced = i.effective_reduced_motion();
        let id = format!("{}{name}", i.prefix);
        let salt = mix_salt(i.salt.get(), dark, reduced);
        rune::memo::memo_with_hash(id.clone(), mix(i.version.get(), salt), || {
            i.render::<S>(name, dark, reduced).key(id)
        })
    }

    /// Renders `name(view)` directly outside the memo cache.
    pub fn render_uncached<S: 'static>(&self, name: &str, dark: bool) -> El {
        let i = &self.inner;
        i.dark.set(dark);
        i.render::<S>(name, dark, i.effective_reduced_motion())
    }

    /// Recompiles `sources` and swaps the VM, carrying `saveHotState()` into `loadHotState(state)`.
    pub fn reload(&self, sources: Sources) -> Result<Reload, ScriptError> {
        let start = rune::time::now();
        let compiled = sources
            .compile()
            .inspect_err(|e| self.inner.log(LogLevel::Error, &e.message))?;
        let compile = start.elapsed();
        let mut report = self
            .inner
            .swap(compiled)
            .inspect_err(|e| self.inner.log(LogLevel::Error, &e.message))?;
        report.compile = compile;
        *self.inner.sources.borrow_mut() = sources;
        self.inner.note_reload(report);
        Ok(report)
    }

    /// Fires host signal `name` with `args`.
    pub fn fire(&self, name: &str, args: impl IntoIterator<Item = Data>) -> bool {
        let args: Vec<Data> = args.into_iter().collect();
        let fired = self.inner.enter(None, |vm, session| vm.fire(session, name, args));
        fired.is_some_and(|f| f.unwrap_or(false))
    }

    /// Calls exported function `name` as a task.
    pub fn call(&self, name: &str, args: impl IntoIterator<Item = Data>) -> Result<(), ScriptError> {
        let args: Vec<Data> = args.into_iter().collect();
        let name_owned = name.to_owned();
        let ran = self.inner.enter(None, |vm, session| {
            let module = vm.module_handle();
            let run_task = vm.run_task;
            session
                .with_ctx(move |ctx| -> Result<(), ScriptError> {
                    let f = export_fn_in_ctx(ctx, module, &name_owned).ok_or_else(|| {
                        ScriptError::new(ErrorKind::Missing, format!("no function {name_owned}"))
                    })?;
                    let js_args: Vec<Val> = args.iter().map(|a| a.to_val(ctx)).collect();
                    Vm::spawn_task_in_ctx(ctx, run_task, f, &js_args)
                })
                .map_err(ScriptError::from)?
        });
        ran.unwrap_or_else(|| Err(self.inner.not_running()))
    }

    /// Calls exported function `name` synchronously and returns its [`Data`] result.
    pub fn query(&self, name: &str, args: impl IntoIterator<Item = Data>) -> Result<Data, ScriptError> {
        let args: Vec<Data> = args.into_iter().collect();
        let name_owned = name.to_owned();
        let ran = self.inner.enter(None, |vm, session| {
            let module = vm.module_handle();
            session
                .with_ctx(move |ctx| -> Result<Data, ScriptError> {
                    let f = export_fn_in_ctx(ctx, module, &name_owned).ok_or_else(|| {
                        ScriptError::new(ErrorKind::Missing, format!("no function {name_owned}"))
                    })?;
                    let js_args: Vec<Val> = args.iter().map(|a| a.to_val(ctx)).collect();
                    let out = ctx
                        .call_fn_val(f, Val::UNDEFINED, &js_args)
                        .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
                    Ok(Data::from_val(ctx, out))
                })
                .map_err(ScriptError::from)?
        });
        ran.unwrap_or_else(|| Err(self.inner.not_running()))
    }

    pub fn error(&self) -> Option<ScriptError> {
        self.inner.failed.borrow().clone()
    }

    pub fn log(&self) -> Vec<LogLine> {
        self.inner.log.borrow().iter().cloned().collect()
    }

    pub fn metrics(&self) -> Metrics {
        self.inner.metrics.get()
    }

    /// Runs a full garbage collection cycle (call from `App::on_rest`).
    pub fn collect_garbage(&self) {
        if let Some(vm) = self.inner.vm()
            && let Ok(mut session) = vm.session.try_borrow_mut()
        {
            vm.collect_pins(&mut session);
            session.collect_garbage();
        }
    }

    /// Reachable heap bytes held by the VM.
    pub fn memory(&self) -> usize {
        self.inner.vm().map_or(0, |vm| {
            vm.session
                .try_borrow()
                .map_or(0, |s| s.memory_bytes())
        })
    }

    /// Prefix of every memo id this script's surfaces use.
    pub fn memo_prefix(&self) -> &str {
        &self.inner.prefix
    }

    pub fn sources(&self) -> Sources {
        self.inner.sources.borrow().clone()
    }

    /// Runs `f` with the live PsychoScript [`Session`].
    pub fn with_session<R>(&self, f: impl FnOnce(&mut Session) -> R) -> Option<R> {
        let vm = self.inner.vm()?;
        let mut session = vm.session.borrow_mut();
        Some(f(&mut session))
    }

    /// Runs `f` with a borrowed [`HostCtx`] of the live VM.
    pub fn with_ctx<R: 'static>(&self, f: impl FnOnce(&mut HostCtx<'_>) -> R + 'static) -> Option<R> {
        let vm = self.inner.vm()?;
        let mut session = vm.session.borrow_mut();
        session.with_ctx(f).ok()
    }

    #[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
    pub(crate) fn inner(&self) -> &Rc<Inner> {
        &self.inner
    }
}

impl Inner {
    pub(crate) fn effective_reduced_motion(&self) -> bool {
        self.reduced_motion.get() || self.force_reduced_motion.get()
    }

    pub(crate) fn vm(&self) -> Option<Rc<Vm>> {
        self.vm.borrow().clone()
    }

    fn fail(&self, err: ScriptError) {
        self.log(LogLevel::Error, &err.message);
        *self.failed.borrow_mut() = Some(err);
        self.bump();
    }

    fn bump(&self) {
        self.version.set(self.version.get().wrapping_add(1));
    }

    pub(crate) fn log(&self, level: LogLevel, message: &str) {
        if let Some(f) = &self.options.on_log {
            f(level, message);
        }
        let mut log = self.log.borrow_mut();
        if log.len() == 256 {
            log.pop_front();
        }
        log.push_back(LogLine { level, message: message.to_owned() });
    }

    /// Runs one entry into the VM under the per-entry CPU-time slice watchdog and records metrics.
    pub(crate) fn timed<R>(&self, vm: &Vm, f: impl FnOnce(&Vm, &mut Session) -> R) -> R {
        let mut session = vm.session.borrow_mut();
        self.run_timed(vm, &mut session, f)
    }

    pub(crate) fn limit_ms(&self) -> u64 {
        self.options.time_limit.as_millis().max(1) as u64
    }

    pub(crate) fn gc_step(&self, vm: &Vm) {
        if let Ok(mut session) = vm.session.try_borrow_mut() {
            session.gc_step();
        }
    }

    /// Like [`Inner::timed`], returning `None` if `vm.session` is already borrowed on the current stack.
    pub(crate) fn try_timed<R>(&self, vm: &Vm, f: impl FnOnce(&Vm, &mut Session) -> R) -> Option<R> {
        let mut session = vm.session.try_borrow_mut().ok()?;
        Some(self.run_timed(vm, &mut session, f))
    }

    fn run_timed<R>(&self, vm: &Vm, session: &mut Session, f: impl FnOnce(&Vm, &mut Session) -> R) -> R {
        vm.collect_pins(session);
        let limit_ms = self.limit_ms();
        session.arm_slice(limit_ms);
        let start = rune::time::now();
        let out = f(vm, session);
        session.disarm_slice();
        let mut m = self.metrics.get();
        m.vm_calls += 1;
        m.vm_time += start.elapsed();
        self.metrics.set(m);
        out
    }

    pub(crate) fn enter<R>(
        &self,
        tx: Option<&mut Tx>,
        f: impl FnOnce(&Vm, &mut Session) -> Result<R, ScriptError>,
    ) -> Option<Result<R, ScriptError>> {
        let vm = self.vm()?;
        let limit_ms = self.limit_ms();
        let out = self.timed(&vm, |vm, session| {
            let out = f(vm, session);
            task::drain_defers(session, limit_ms);
            out
        });
        if let Err(e) = &out {
            self.log(LogLevel::Error, &e.message);
        }
        self.settle(&vm, tx, true);
        Some(out)
    }

    fn settle(&self, vm: &Vm, tx: Option<&mut Tx>, bump: bool) {
        if bump {
            self.bump();
        }
        let mut session = vm.session.borrow_mut();
        let rejections = session.take_unhandled_rejections();
        session.gc_step();
        let sched = session.with_user_data_mut::<Sched, _>(|s| {
            let errors = std::mem::take(&mut s.errors);
            let deadline = s.next_deadline();
            (errors, deadline, s.wait_for(deadline), s.take_changed())
        });
        drop(session);
        for msg in rejections {
            self.log(LogLevel::Error, &format!("Unhandled promise rejection: {msg}"));
        }
        let Some((errors, deadline, wait, changed)) = sched else {
            return;
        };
        for e in errors {
            self.log(LogLevel::Error, &e.message);
        }
        self.deadline.set(deadline.unwrap_or(f64::INFINITY));
        match (tx, wait) {
            (Some(tx), Some(wait)) => {
                if let Ok(wait) = Duration::try_from_secs_f64(wait) {
                    tx.wake_after(wait);
                }
            }
            (None, Some(_)) if changed => self.shared.wake(),
            _ => {}
        }
    }

    pub(crate) fn note_schedule(&self, vm: &Vm) {
        let session = vm.session.borrow();
        let pending_jobs = session.has_pending_jobs();
        let Some((changed, deadline, defers)) = session.with_user_data_mut::<Sched, _>(|s| {
            (s.take_changed(), s.next_deadline(), s.has_defers())
        }) else {
            return;
        };
        if changed || defers || pending_jobs {
            self.deadline.set(if defers || pending_jobs {
                self.clock.get()
            } else {
                deadline.unwrap_or(f64::INFINITY)
            });
            self.shared.mark();
            self.shared.wake();
        }
    }

    pub(crate) fn queue_scroll(
        &self,
        path: &str,
        cb: &Rc<Callback>,
        key: Option<&Rc<str>>,
        at: rune::ScrollPos,
    ) {
        if self.vm().is_none_or(|vm| vm.id != cb.vm) {
            return;
        }
        if self.scroll.borrow_mut().queue(path, cb, key, at) {
            self.shared.wake();
        }
    }

    pub(crate) fn should_scroll_to(&self, list_key: &str, idx: usize) -> bool {
        self.scroll.borrow().should_scroll_to(list_key, idx)
    }

    pub(crate) fn queue_scroll_to(
        &self,
        list_key: String,
        row_key: String,
        idx: usize,
        inline: bool,
    ) {
        self.scroll
            .borrow_mut()
            .queue_scroll_to(list_key, row_key, idx, inline);
        self.shared.mark();
        self.shared.wake();
    }

    pub(crate) fn clear_scroll_to(&self, list_key: &str) {
        self.scroll.borrow_mut().clear_scroll_to(list_key);
    }

    fn deliver_scroll(&self, vm: &Vm, pending: Vec<(Box<str>, PendingScroll)>, tx: &mut Tx) -> bool {
        let mut delivered = false;
        for (path, item) in pending {
            if item.cb.vm != vm.id {
                continue;
            }
            self.scroll.borrow_mut().record_last(path, item.snap);
            let event = Event {
                kind: "scroll",
                key: item.key.as_deref(),
                mods: None,
                rows: None,
                entered: None,
                scroll: Some(item.pos),
                fields: Rc::new([]),
            };
            self.handle(&item.cb, event, Some(tx));
            delivered = true;
        }
        delivered
    }

    fn poll(&self, now: f64, tx: &mut Tx) -> bool {
        self.clock.set(now);
        #[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
        let reloaded = crate::watch::apply(self);
        #[cfg(not(all(feature = "watch", not(target_arch = "wasm32"))))]
        let reloaded = false;

        let scroll_to = self.scroll.borrow_mut().take_scroll_to();
        for target in scroll_to {
            tx.instant();
            if target.inline {
                tx.scroll_into_view(format!("{}/{}", target.list_key, target.row_key));
            } else {
                tx.scroll_into_view_in(target.list_key, target.row_key);
            }
        }

        let arrived = self.shared.take_dirty();
        let pending_scroll = self.scroll.borrow_mut().take_pending();
        let task_due = arrived || now >= self.deadline.get();
        if !task_due && pending_scroll.is_empty() {
            if let Some(vm) = self.vm() {
                vm.session
                    .borrow()
                    .with_user_data_mut::<Sched, _>(|s| s.set_clock(now));
            }
            return reloaded;
        }
        let Some(vm) = self.vm() else { return reloaded };
        let scrolled = if pending_scroll.is_empty() {
            false
        } else {
            vm.session
                .borrow()
                .with_user_data_mut::<Sched, _>(|s| s.set_clock(now));
            self.deliver_scroll(&vm, pending_scroll, tx)
        };
        let resumed = if task_due {
            let limit_ms = self.limit_ms();
            let resumed = self.timed(&vm, |_, session| task::poll(session, now, limit_ms));
            self.settle(&vm, Some(tx), resumed > 0);
            resumed
        } else {
            0
        };
        reloaded || scrolled || resumed > 0
    }

    pub(crate) fn handle(&self, cb: &Callback, event: Event<'_>, tx: Option<&mut Tx>) {
        if self.vm().is_none_or(|vm| vm.id != cb.vm) {
            return;
        }
        let func_handle = cb.func;
        let kind = event.kind;
        let key_owned = event.key.map(str::to_owned);
        let mods = event.mods;
        let rows = event.rows;
        let entered = event.entered;
        let scroll = event.scroll;
        let fields = event.fields.clone();
        self.enter(tx, |vm, session| {
            let keys = vm.keys.clone();
            let run_task = vm.run_task;
            session
                .with_ctx(move |ctx| {
                    let ev = Event {
                        kind,
                        key: key_owned.as_deref(),
                        mods,
                        rows,
                        entered,
                        scroll,
                        fields,
                    };
                    let ev_val = ev.to_val(ctx, &keys);
                    let f = ctx.get_fn(func_handle);
                    Vm::spawn_task_in_ctx(ctx, run_task, f, &[ev_val])
                })
                .map_err(ScriptError::from)?
        });
    }

    pub(crate) fn reload_from_card(&self, _tx: &mut Tx) {
        let sources = self.sources.borrow().clone();
        let start = rune::time::now();
        let swapped = sources.compile().and_then(|c| {
            let compile = start.elapsed();
            self.swap(c).map(|r| Reload { compile, ..r })
        });
        match swapped {
            Ok(report) => self.note_reload(report),
            Err(err) => self.fail(err),
        }
    }

    #[cfg(all(feature = "watch", not(target_arch = "wasm32")))]
    pub(crate) fn set_sources(&self, sources: Sources) {
        *self.sources.borrow_mut() = sources;
    }

    pub(crate) fn note_reload(&self, report: Reload) {
        let mut m = self.metrics.get();
        m.reloads += 1;
        m.last_reload = Some(report);
        self.metrics.set(m);
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        let (compile, swap) = (ms(report.compile), ms(report.swap));
        self.log(
            LogLevel::Info,
            &format!(
                "reloaded in {:.2} ms: compile {compile:.2} ms, swap {swap:.2} ms",
                compile + swap
            ),
        );
    }

    pub(crate) fn swap(&self, compiled: Compiled) -> Result<Reload, ScriptError> {
        let start = rune::time::now();
        let old = self.vm();
        let saved = old.as_ref().and_then(|vm| {
            let module = vm.module_handle();
            let res = self.timed(vm, |_, session| {
                session.with_ctx(move |ctx| -> Result<Option<Data>, String> {
                    let Some(save) = export_fn_in_ctx(ctx, module, "saveHotState") else {
                        return Ok(None);
                    };
                    match ctx.call_fn_val(save, Val::UNDEFINED, &[]) {
                        Ok(v) => Ok(Some(Data::from_val(ctx, v))),
                        Err(e) => Err(ctx.format_val(e)),
                    }
                })
            });
            match res {
                Ok(Ok(data)) => data,
                Ok(Err(msg)) => {
                    self.log(LogLevel::Warn, &format!("saveHotState: {msg}"));
                    None
                }
                Err(diag) => {
                    self.log(LogLevel::Warn, &format!("saveHotState: {}", diag.message_lossy()));
                    None
                }
            }
        });

        let base = match self.spare.take() {
            Some(base) => base,
            None => self.base()?,
        };
        let (vm, loader) = Vm::new(base, &Rc::new(compiled), self.clock.get())?;
        let vm = Rc::new(vm);

        let vm_in = vm.clone();
        self.timed(&vm, |_, session| -> Result<(), ScriptError> {
            session
                .with_ctx(move |ctx| -> Result<(), ScriptError> {
                    let entry_val = loader
                        .load_entry(ctx)
                        .map_err(|err_val| ScriptError::new(ErrorKind::Runtime, ctx.format_val(err_val)))?;
                    vm_in.set_module_in_ctx(ctx, entry_val)?;
                    Ok(())
                })
                .map_err(ScriptError::from)?
        })?;

        if let Some(start_fn) = self.options.start.clone() {
            let module = vm.module_handle();
            let vm_id = vm.id;
            self.timed(&vm, |_, session| -> Result<(), ScriptError> {
                session
                    .with_ctx(move |ctx| -> Result<(), ScriptError> {
                        let mod_val = module.map_or(Val::UNDEFINED, |h| ctx.get_val(h));
                        start_fn(ctx, mod_val, vm_id).map_err(ScriptError::from)
                    })
                    .map_err(ScriptError::from)?
            })?;
        }

        if let Some(saved) = saved {
            let module = vm.module_handle();
            self.timed(&vm, |_, session| -> Result<(), ScriptError> {
                session
                    .with_ctx(move |ctx| -> Result<(), ScriptError> {
                        if let Some(load) = export_fn_in_ctx(ctx, module, "loadHotState") {
                            let arg = saved.to_val(ctx);
                            ctx.call_fn_val(load, Val::UNDEFINED, &[arg])
                                .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))?;
                        }
                        Ok(())
                    })
                    .map_err(ScriptError::from)?
            })?;
        }

        *self.vm.borrow_mut() = Some(vm);
        *self.failed.borrow_mut() = None;
        self.warned.borrow_mut().clear();
        self.scroll.borrow_mut().clear();
        self.salt.set(self.salt.get().wrapping_add(1));
        if let Some(vm) = self.vm() {
            self.settle(&vm, None, true);
        }
        drop(old);
        Ok(Reload { compile: Duration::ZERO, swap: start.elapsed() })
    }

    fn base(&self) -> Result<Base, ScriptError> {
        let weak = self.weak.clone();
        let log: Rc<dyn Fn(LogLevel, String)> = Rc::new(move |level, message| {
            if let Some(i) = weak.upgrade() {
                i.log(level, &message);
            }
        });
        Base::new(Setup {
            shared: self.shared.clone(),
            memory_limit: self.options.memory_limit,
            slice_ms: self.limit_ms(),
            nodes: self.nodes.clone(),
            host: self.options.setup.clone(),
            log,
        })
    }

    pub(crate) fn prewarm(&self) {
        if self.spare.borrow().is_none() {
            let base = self.base().ok();
            *self.spare.borrow_mut() = base;
        }
    }

}
