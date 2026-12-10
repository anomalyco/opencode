//! What every plugin VM gets: the `@opencode/plugin` and `@opencode/ui` modules, the app's
//! palette, elevations and type, its host nodes, and the hooks that start a half's setup and
//! put the app within the bindings' reach around every entry from the UI.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use rune::{TextStyle, Tx};
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{CompletionLimits, Data, Host, JsError, JsFn, JsObj, JsResult, LogLevel, ScriptOptions};

pub use opencode_plugin_runtime::theme::palette;
use opencode_plugin_runtime::theme::shadows;

use super::plugin::{Contribs, Half, Kind};
use crate::App;
use crate::plugin_host::{bridge, console, cx, requests, surfaces, ui};

/// One VM's view of its half, held by every binding it has.
pub struct Vmx {
    pub half: Rc<Half>,
    /// The VM's id, once its entry module ran (`ScriptOptions::start`).
    pub vm: Cell<u64>,
    /// `require("@rune/signal").new`.
    pub script_signal: JsFn,
    /// The hot-state object shared with `@opencode/plugin` (`save` / `load`).
    pub hot: JsObj,
    warned: RefCell<HashSet<String>>,
}

impl Vmx {
    /// Runs `f` on the contributions this VM is adding to: its setup's, or the running ones.
    pub fn with_contribs<R>(&self, f: impl FnOnce(&mut Contribs) -> R) -> R {
        let mut made = self.half.made.borrow_mut();
        match made.as_mut() {
            Some((vm, c)) if *vm == self.vm.get() => f(c),
            _ => f(&mut self.half.contribs.borrow_mut()),
        }
    }

    /// Writes `message` to the console once per VM.
    pub fn warn(&self, message: &str) {
        if self.warned.borrow_mut().insert(message.to_owned()) {
            console::push(&self.half.id, LogLevel::Warn, message);
        }
    }
}

/// Returns the [`Vmx`] attached to `ctx`'s active PsychoScript VM, if any.
pub fn vmx_of(ctx: &HostCtx<'_>) -> Option<Rc<Vmx>> {
    ctx.get_user_data::<Rc<Vmx>>()
}

/// Invokes a pinned [`JsFn`] inside the running plugin VM `vm_id` (window half or app half),
/// wired into `opencode_plugin_runtime::contracts::Hooks::invoke_in_vm` for cross-VM contract calls.
#[allow(dead_code)]
pub fn invoke_in_vm(vm_id: u64, f: &JsFn, args: &[Data]) -> Result<Data, String> {
    if let Some(res) = cx::with_app(|app| {
        app.plugins
            .list
            .iter()
            .find_map(|p| p.script().filter(|s| s.vm_id() == Some(vm_id)))
            .map(|script| script.eval_fn(f, args).map_err(|e| e.message))
    })
    .flatten()
    {
        return res;
    }
    if let Some(res) = super::app_half::invoke_in_vm(vm_id, f, args) {
        return res;
    }
    Err(format!("contract provider VM {vm_id} is no longer running"))
}

/// The options every plugin half's script runs with.
pub fn options(half: Rc<Half>) -> ScriptOptions {
    let kind = half.kind;
    let strict_props = cfg!(debug_assertions)
        || crate::flag("--plugin-hot")
        || half.tier == crate::plugin_host::Tier::Dev;
    let log_half = half.clone();
    let around_half = half.clone();
    let mut options = ScriptOptions::new()
        .with_ui(kind == Kind::Window)
        .completion_limits(CompletionLimits::DEFAULT)
        .strict_props(strict_props)
        .palette(Rc::new(palette))
        .shadows(Rc::new(shadows))
        .text(TextStyle::new(13.0, 440.0), [440.0, 530.0, 600.0, 700.0])
        .setup(move |host| setup(host, &half))
        .start(move |ctx, module, vm| start(ctx, module, vm, kind))
        .around(move |state, tx, run| around(state, tx, run, &around_half))
        .around_read(around_read)
        .on_log(move |level, line| {
            if level == LogLevel::Error {
                surfaces::note_error();
            }
            console::push(&log_half.id, level, line)
        });
    if kind == Kind::Window {
        for node in ui::nodes::all() {
            options = options.node(node);
        }
    }
    options
}

fn setup(host: &mut Host<'_>, half: &Rc<Half>) -> JsResult<()> {
    let hot = opencode_plugin_runtime::contribs::register_modules(host)?;
    let sig_val = host.script_signal();
    let ctx = host.ctx();
    let script_signal = JsFn::pin(ctx, sig_val)
        .ok_or_else(|| JsError::runtime("script_signal is not callable"))?;
    // Non-fatal: if installing the timer wrapper fails for any reason, mark this half's timers
    // Unknown so quiescent polling fails closed without breaking plugin startup.
    if install_timer_tracker(ctx, half).is_err() {
        half.timers.borrow_mut().mark_unknown();
    }
    let vmx = Rc::new(Vmx {
        half: half.clone(),
        vm: Cell::new(0),
        script_signal,
        hot,
        warned: RefCell::default(),
    });
    ctx.set_user_data(vmx);
    Ok(())
}

/// Wraps the VM's prelude timer entrypoints (`setTimeout`, `setInterval`, `clearTimeout`,
/// `clearInterval`, `AbortSignal.timeout`, `task.defer`, `task.delay`, `task.wait`) via direct
/// `HostCtx::{get_global,set_global}` bindings (never referencing `globalThis`, which PsychoScript
/// excludes) so armed/cancelled timers update `half.timers` using the real elapsed clock.
fn install_timer_tracker(ctx: &mut HostCtx<'_>, half: &Rc<Half>) -> JsResult<()> {
    let orig_st = ctx.get_global("setTimeout").unwrap_or(Val::UNDEFINED);
    let orig_si = ctx.get_global("setInterval").unwrap_or(Val::UNDEFINED);
    let orig_ct = ctx.get_global("clearTimeout").unwrap_or(Val::UNDEFINED);
    let orig_ci = ctx.get_global("clearInterval").unwrap_or(Val::UNDEFINED);
    let task_obj = ctx.get_global("task").unwrap_or(Val::UNDEFINED);
    let abort_sig = ctx.get_global("AbortSignal").unwrap_or(Val::UNDEFINED);
    let note_half = Rc::clone(half);
    let note = ctx.new_local_fn("__opencode_note_timer", move |ctx, args| {
        let delay = args.get(0).as_f64().unwrap_or(0.0);
        let raw_id = args.get(1).as_f64().unwrap_or(0.0);
        let timer_id = (raw_id.is_finite() && raw_id >= 1.0).then_some(raw_id as u64);
        let now = cx::with_app(super::poll_state::real_clock_now)
            .unwrap_or_else(super::app_half::real_clock_now);
        note_half.timers.borrow_mut().note(ctx.vm_id(), now, delay, timer_id);
        super::poll_state::note_timer_armed(note_half.kind);
        Ok(Val::UNDEFINED)
    });
    let cancel_half = Rc::clone(half);
    let cancel = ctx.new_local_fn("__opencode_cancel_timer", move |ctx, args| {
        let raw_id = args.get(0).as_f64().unwrap_or(0.0);
        if raw_id.is_finite() && raw_id >= 1.0 {
            cancel_half.timers.borrow_mut().cancel(ctx.vm_id(), raw_id as u64);
        }
        Ok(Val::UNDEFINED)
    });
    let wrap = opencode_plugin_runtime::chunk::eval(
        ctx,
        "=opencode.timers",
        "return (function(origST, origSI, origCT, origCI, taskObj, abortSig, note, cancel) {
          const MAX_MS = 2147483647;
          const live = Object.create(null);
          function wrapClear(orig) {
            if (typeof orig !== 'function') return orig;
            return function(id) {
              const res = orig(id);
              let n;
              try { n = typeof id === 'number' ? id : Number(id); } catch (_) { n = NaN; }
              if (n >= 1 && Number.isFinite(n)) {
                delete live[n];
                cancel(n);
              }
              return res;
            };
          }
          const wrappedST = typeof origST === 'function' ? function(fn, ms, ...args) {
            if (typeof fn !== 'function') return origST(fn, ms, ...args);
            const n = ms === undefined ? 0 : +ms;
            const d = n > 0 && n <= MAX_MS ? n / 1000 : 0;
            const id = origST(fn, n, ...args);
            note(d, id);
            return id;
          } : origST;
          const wrappedSI = typeof origSI === 'function' ? function(fn, ms, ...args) {
            if (typeof fn !== 'function') return origSI(fn, ms, ...args);
            const n = ms === undefined ? 0 : +ms;
            const d = n > 0 && n <= MAX_MS ? n / 1000 : 0;
            let id = 0;
            id = origSI(function(...a) {
              try { return fn.apply(this, a); } finally { if (id > 0 && live[id]) note(d, id); }
            }, n, ...args);
            if (id > 0) {
              live[id] = true;
              note(d, id);
            }
            return id;
          } : origSI;
          if (abortSig && typeof abortSig.timeout === 'function') {
            const origAT = abortSig.timeout;
            abortSig.timeout = function(ms) {
              const n = Number(ms);
              const sig = origAT.call(this, n);
              note(n / 1000, 0);
              return sig;
            };
          }
          if (taskObj) {
            if (typeof taskObj.defer === 'function') {
              const origDefer = taskObj.defer;
              taskObj.defer = function(fn, ...args) {
                const h = origDefer.call(this, fn, ...args);
                note(0, 0);
                return h;
              };
            }
            if (typeof taskObj.delay === 'function') {
              const origDelay = taskObj.delay;
              taskObj.delay = function(sec, fn, ...args) {
                const h = origDelay.call(this, sec, fn, ...args);
                note(typeof sec === 'number' && sec > 0 ? sec : 0, 0);
                return h;
              };
            }
            if (typeof taskObj.wait === 'function') {
              const origWait = taskObj.wait;
              taskObj.wait = function(sec) {
                const p = origWait.call(this, sec);
                note(typeof sec === 'number' && sec > 0 ? sec : 0, 0);
                return p;
              };
            }
          }
          return {
            setTimeout: wrappedST,
            setInterval: wrappedSI,
            clearTimeout: wrapClear(origCT),
            clearInterval: wrapClear(origCI),
          };
        });",
    )?;
    let wrapped = opencode_plugin_runtime::js::call_fn_val(
        ctx,
        wrap,
        Val::UNDEFINED,
        &[orig_st, orig_si, orig_ct, orig_ci, task_obj, abort_sig, note, cancel],
    )?;
    for key in ["setTimeout", "setInterval", "clearTimeout", "clearInterval"] {
        if let Some(v) = ctx.obj_get_str(wrapped, key)
            && ctx.is_fn(v)
        {
            ctx.set_global(key, v);
        }
    }
    Ok(())
}

/// Runs the half's setup with its `ctx`, collecting its contributions for VM `vm`.
fn start(ctx: &mut HostCtx<'_>, module: Val, vm: u64, kind: Kind) -> JsResult<()> {
    let vmx = vmx_of(ctx).ok_or_else(|| JsError::runtime("the plugin host isn't set up"))?;
    vmx.vm.set(vm);
    opencode_plugin_runtime::contribs::verify_module_half(ctx, module, kind)?;
    let fire_val = opencode_plugin_runtime::chunk::eval(
        ctx,
        "=opencode.fire",
        "return (function(signal, ...args) { signal.Fire(...args); });",
    )?;
    let fire = JsFn::pin(ctx, fire_val)
        .ok_or_else(|| JsError::runtime("failed to pin signal fire helper"))?;
    vmx.half.fire.borrow_mut().insert(vm, fire);
    let async_count = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    vmx.half.in_flight_async.borrow_mut().insert(vm, async_count.clone());
    opencode_plugin_runtime::js::install_async_tracker(ctx, async_count)?;
    *vmx.half.made.borrow_mut() = Some((vm, Contribs::default()));
    vmx.half.editors_made.set(0);
    let plugin_ctx = bridge::ctx::build(ctx, &vmx, &vmx.hot)?;
    let k_setup = ctx.key("__setup");
    let setup_fn = ctx
        .obj_get(module, k_setup)
        .ok_or_else(|| JsError::runtime("the module is missing __setup"))?;
    opencode_plugin_runtime::js::call_fn_val(ctx, setup_fn, module, &[plugin_ctx])?;
    // Fire `ctx.Disposing("reload")` on the previous VM only AFTER the new VM compiled and its
    // `setup(ctx)` succeeded, while the old VM is still alive in `rune_psychoscript::Inner::swap`.
    if let Some(old_vm) = vmx.half.adopted_vm.get().filter(|&old| old != vm) {
        fire_reload_disposing(old_vm, &vmx.half);
    }
    Ok(())
}

/// Fires `ctx.Disposing("reload")` on the previous VM (`old_vm`) while it is still alive inside
/// `rune_psychoscript::Inner::swap`.
fn fire_reload_disposing(old_vm: u64, half: &Rc<Half>) {
    let old_fire = half.fire.borrow().get(&old_vm).cloned();
    let old_sig = half.signals.borrow().get(&(old_vm, "ctx.Disposing".to_owned())).cloned();
    let (Some(old_fire), Some(old_sig)) = (old_fire, old_sig) else { return };
    let reason = opencode_plugin_spec::DisposeReason::Reload.as_str();
    let fired_window = cx::with_app(|app| {
        if let Some(script) = app
            .plugins
            .list
            .iter()
            .find(|p| Rc::ptr_eq(&p.half, half))
            .and_then(|p| p.script())
            .filter(|s| s.vm_id() == Some(old_vm))
        {
            script
                .spawn_fn_with(&old_fire, |ctx| vec![old_sig.val(ctx), ctx.new_str(reason)], None)
                .ok();
            return true;
        }
        false
    })
    .unwrap_or(false);
    if !fired_window
        && let Some(app_half) = super::app_half::find(&half.id)
        && app_half.script.vm_id() == Some(old_vm)
    {
        app_half
            .script
            .spawn_fn_with(&old_fire, |ctx| vec![old_sig.val(ctx), ctx.new_str(reason)], None)
            .ok();
    }
}

/// Every press, hover, visible-rows or error-card Reload entry: the app within reach, then
/// adopt any VM swapped in by `rune-psychoscript`'s error card and carry out what the plugin
/// asked for in the same transaction.
fn around(state: &mut dyn Any, mut tx: Option<&mut Tx>, run: &mut dyn FnMut(Option<&mut Tx>), half: &Rc<Half>) {
    let Some(app) = state.downcast_mut::<App>() else { return run(tx) };
    cx::enter(app, || run(tx.as_deref_mut()));
    if crate::plugin_host::aux_windows::is_aux(app) {
        crate::plugin_host::aux_windows::forward_requests(app);
        return;
    }
    if half.made.borrow().is_some() {
        super::lifecycle::adopt_card_reload(app, half, tx.as_deref_mut());
    }
    match tx {
        Some(tx) => requests::carry_out(app, tx),
        None => app.plugins.asked.set(true),
    }
}

fn around_read(state: &dyn Any, run: &mut dyn FnMut()) {
    match state.downcast_ref::<App>() {
        Some(app) => cx::enter(app, run),
        None => run(),
    }
}
