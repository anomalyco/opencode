//! What every plugin VM gets: the `@opencode/plugin` and `@opencode/ui` modules, the app's
//! palette, elevations and type, its host nodes, and the hooks that start a half's setup and
//! put the app within the bindings' reach around every entry from the UI.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use mlua::{Function, Lua, Table};
use rune::{TextStyle, Tx};
use rune_luau::{Host, LogLevel, ScriptOptions};

pub use opencode_plugin_runtime::theme::palette;
use opencode_plugin_runtime::theme::shadows;

use super::plugin::{Contribs, Half, Kind};
use crate::App;
use crate::plugin_host::{bridge, console, cx, requests, services, surfaces, ui};

/// One VM's view of its half, held by every binding it has.
pub struct Vmx {
    pub half: Rc<Half>,
    /// The VM's id, once its entry module ran (`ScriptOptions::start`).
    pub vm: Cell<u64>,
    /// `require("@rune/signal").new`.
    pub script_signal: Function,
    /// The host's async functions, by name.
    pub asyncs: Table,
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

/// The options every plugin half's script runs with.
pub fn options(half: Rc<Half>) -> ScriptOptions {
    let kind = half.kind;
    let log_half = half.clone();
    let around_half = half.clone();
    let mut options = ScriptOptions::new()
        .palette(Rc::new(palette))
        .shadows(Rc::new(shadows))
        .text(TextStyle::new(13.0, 440.0), [440.0, 530.0, 600.0, 700.0])
        .setup(move |host| setup(host, &half))
        .start(move |lua, module, vm| start(lua, module, vm, kind))
        .around(move |state, tx, run| around(state, tx, run, &around_half))
        .around_read(around_read)
        .on_log(move |level, line| {
            if level == LogLevel::Error {
                surfaces::note_error();
            }
            console::push(&log_half.id, level, line)
        });
    for node in ui::nodes::all() {
        options = options.node(node);
    }
    options
}

fn setup(host: &Host<'_>, half: &Rc<Half>) -> mlua::Result<()> {
    let lua = host.lua();
    let hot = opencode_plugin_runtime::contribs::register_modules(host)?;
    let asyncs = lua.create_table()?;
    services::asyncs(host, &asyncs, half)?;
    let vmx = Rc::new(Vmx { half: half.clone(), vm: Cell::new(0), script_signal: host.script_signal()?, asyncs, warned: RefCell::default() });
    ui::virtual_list::wrap(lua, &vmx)?;
    lua.set_named_registry_value("opencode.hot", hot)?;
    lua.set_app_data(vmx);
    Ok(())
}

/// Runs the half's setup with its `ctx`, collecting its contributions for VM `vm`.
fn start(lua: &Lua, module: &Table, vm: u64, kind: Kind) -> mlua::Result<()> {
    let vmx = lua.app_data_ref::<Rc<Vmx>>().map(|v| v.clone()).ok_or_else(|| mlua::Error::runtime("the plugin host isn't set up"))?;
    vmx.vm.set(vm);
    opencode_plugin_runtime::contribs::verify_module_half(module, kind)?;
    let fire: Function = opencode_plugin_runtime::chunk::load(lua, "return function(signal, ...) signal:Fire(...) end").call(())?;
    vmx.half.fire.borrow_mut().insert(vm, fire);
    *vmx.half.made.borrow_mut() = Some((vm, Contribs::default()));
    vmx.half.editors_made.set(0);
    let hot: Table = lua.named_registry_value("opencode.hot")?;
    let ctx = bridge::ctx::build(lua, &vmx, &hot)?;
    let setup: Function = module.raw_get("__setup")?;
    setup.call::<()>(ctx)?;
    // Fire `ctx.Disposing("reload")` on the previous VM only AFTER the new VM compiled and its
    // `setup(ctx)` succeeded, while the old VM is still alive in `rune_luau::Inner::swap`.
    if let Some(old_vm) = vmx.half.adopted_vm.get().filter(|&old| old != vm) {
        let old_fire = vmx.half.fire.borrow().get(&old_vm).cloned();
        let old_sig = vmx.half.signals.borrow().get(&(old_vm, "ctx.Disposing".to_owned())).cloned();
        if let (Some(old_fire), Some(old_sig)) = (old_fire, old_sig) {
            old_fire
                .call::<()>((old_sig, opencode_plugin_spec::DisposeReason::Reload.as_str()))
                .ok();
        }
    }
    Ok(())
}

/// Every press, hover, visible-rows or error-card Reload entry: the app within reach, then
/// adopt any VM swapped in by `rune-luau`'s error card and carry out what the plugin asked for
/// in the same transaction.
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
