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

use super::engine::as_script;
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
            .find_map(|p| p.script().and_then(as_script).filter(|s| s.vm_id() == Some(vm_id)))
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
    let plugin = half.id.clone();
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
        .around_read(move |state, run| around_read(state, run, &plugin))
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

const MARKDOWN_COMPONENTS: &str = r#"
return (function(ui, parts) {
    const markdown = ui.markdown;
    ui.markdown = function(props) {
        if (!props || !props.components) return markdown(...arguments);
        const { components, ...native } = props;
        if (native.streaming || !components.task) return markdown(native);
        const { source, size, lineHeight, selectable, highlights, onLink, color, ...layout } = native;
        const blocks = parts(source);
        if (!blocks.length) return markdown(native);
        const stack = [];
        let children = [];
        for (const block of blocks) {
            if (typeof block === "boolean") {
                stack.push({ checked: block, children });
                children = [];
            } else if (block === null) {
                const content = children.length === 1 ? children[0] : ui.col({ gap: 6, minW: 0 }, children);
                const parent = stack.pop();
                children = parent.children;
                const row = components.task({ checked: parent.checked, content });
                children.push(stack.length ? ui.col({ pl: 16, minW: 0 }, [row]) : row);
            } else {
                const [text, offset, length] = block;
                const marks = highlights && highlights.map(h => typeof h === "string" ? h : {
                    ...h, start: Math.max(0, h.start - offset), end: Math.min(length, h.end - offset)
                }).filter(h => typeof h === "string" || h.end > h.start);
                const w = typeof layout.w === "number" ? Math.max(1, layout.w - 16 * Math.max(0, stack.length - 1)) : layout.w;
                children.push(markdown({ source: text, w, size, lineHeight, selectable, onLink, color, highlights: marks }));
            }
        }
        return ui.col({ gap: 6, ...layout }, children);
    };
});
"#;

fn setup(host: &mut Host<'_>, half: &Rc<Half>) -> JsResult<()> {
    super::sources::register_host_chunks();
    let hot = opencode_plugin_runtime::contribs::register_modules(host)?;
    if half.kind == Kind::Window && let Some(ui) = host.get_module("@opencode/ui") {
        let ctx = host.ctx();
        let parts = ctx.new_local_fn("markdown_parts", |ctx, args| {
            use session_view::style::MarkdownPart;
            let source = ctx.as_str(args.get(0)).unwrap_or_default();
            let mut blocks = Vec::new();
            for part in session_view::style::markdown_parts(&source) {
                blocks.push(match part {
                    MarkdownPart::Task { checked } => Val::bool(checked),
                    MarkdownPart::EndTask => Val::NULL,
                    MarkdownPart::Text { source, offset } => {
                        let text = ctx.new_str(source);
                        ctx.new_array_from(&[text, Val::num(offset as f64), Val::num(source.len() as f64)])
                    }
                });
            }
            Ok(ctx.new_array_from(&blocks))
        });
        opencode_plugin_runtime::chunk::eval_call(ctx, "=opencode.markdown", MARKDOWN_COMPONENTS, &[ui, parts])?;
    }
    let sig_val = host.script_signal();
    let ctx = host.ctx();
    let script_signal = JsFn::pin(ctx, sig_val)
        .ok_or_else(|| JsError::runtime("script_signal is not callable"))?;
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
    let old_sig = half.signal(old_vm, "ctx.Disposing");
    let (Some(old_fire), Some(old_sig)) = (old_fire, old_sig) else { return };
    let reason = opencode_plugin_spec::DisposeReason::Reload.as_str();
    let fired_window = cx::with_app(|app| {
        if let Some(script) = app
            .plugins
            .list
            .iter()
            .find(|p| Rc::ptr_eq(&p.half, half))
            .and_then(|p| p.script().and_then(as_script))
            .filter(|s| s.vm_id() == Some(old_vm))
        {
            script
                .spawn_fn_with(&old_fire, |ctx| [old_sig.val(ctx), ctx.new_str(reason)], None)
                .ok();
            return true;
        }
        false
    })
    .unwrap_or(false);
    if !fired_window
        && let Some(app_half) = super::app_half::find(&half.id)
        && let Some(script) = as_script(&*app_half.script)
        && script.vm_id() == Some(old_vm)
    {
        script
            .spawn_fn_with(&old_fire, |ctx| [old_sig.val(ctx), ctx.new_str(reason)], None)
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

// Virtual rows run after the parent surface has left its render scope. Host nodes such as
// ui.image still need the owning plugin to resolve their resources.
fn around_read(state: &dyn Any, run: &mut dyn FnMut(), plugin: &Rc<str>) {
    match state.downcast_ref::<App>() {
        Some(app) => cx::enter(app, || cx::rendering_surface(plugin, "virtualList", &Data::Nil, run)),
        None => run(),
    }
}
