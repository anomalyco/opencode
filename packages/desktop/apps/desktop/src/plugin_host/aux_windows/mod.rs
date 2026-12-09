//! `ctx:AddWindow` contribution and `Windows` service: floating / auxiliary Rune windows
//! owned by individual plugins (enabling Dynamic Island, floating status HUDs, and
//! mini-windows such as `opencode-island`).

mod dispatch;
mod host;
pub mod machine;

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_plugin_runtime::bindings::services::windows as win_binding;
use opencode_plugin_runtime::js::{
    Data, HostCtx, JsError, JsFn, JsResult, Val, arg_str, arg_val, map, method,
};
use opencode_plugin_spec as spec;
use rune::{AppHandle, Tx, WindowHandle};
#[cfg(not(target_arch = "wasm32"))]
use rune_psychoscript::LogLevel;

#[cfg(not(target_arch = "wasm32"))]
pub use host::{aux_live_scale, set_aux_focused_embed};
pub use host::{AUX_HOST, aux_render_context, forward_requests, is_aux, parent_app};
pub use machine::{AuxWindowEffect, AuxWindowEvent, AuxWindowPhase, OpenRequest};
use crate::App;
use crate::palette::pal;
use crate::plugin_host::commands;
use crate::plugin_host::cx::{self, Dep, Request};
use crate::plugin_host::services::{lazy_signals, spec_half, with_app};
use crate::plugin_host::surfaces;
use crate::plugin_host::vm::Vmx;

/// Mutation actions queued via `cx::Request::Window`.
pub enum WindowAction {
    Open { id: String, opts: spec::WindowOpenOptions },
    Close { id: String },
    SetTitle { id: String, title: String },
    SetAlwaysOnTop { id: String, always_on_top: bool },
    Focus { id: String },
    Withdraw { id: String, on_close: Option<JsFn> },
}

/// Runtime record for one plugin-contributed auxiliary window owned by a parent window.
pub struct AuxEntry {
    pub vm_id: Option<u64>,
    pub phase: AuxWindowPhase,
    pub generation: u64,
    pub last_render_stamp: u64,
    pub os_handle: Option<WindowHandle>,
    pub app_handle: Option<AppHandle<App>>,
    /// Captured `onClose` callback when `Contribution.Withdraw()` removed the contribution
    /// before the OS window finished closing.
    pub pending_on_close: Option<JsFn>,
    /// True when withdrawn via `Contribution.Withdraw()` so the entry is removed once closed.
    pub withdrawn: bool,
}

/// Kernel slot on the parent window managing all open/tracked auxiliary plugin windows
/// (zero fields added to `struct App`).
#[derive(Default)]
pub struct AuxWindowManager {
    pub entries: BTreeMap<(Rc<str>, String), AuxEntry>,
}

/// Per-parent-window kernel state slot for auxiliary plugin windows.
pub static AUX_MANAGER: opencode_kernel::Slot<AuxWindowManager> = opencode_kernel::Slot::new();

struct WindowsHost(Rc<str>);

impl win_binding::Service for WindowsHost {
    fn close(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<()> {
        cx::ask(&self.0, Request::Window(WindowAction::Close { id }));
        Ok(())
    }
    fn is_open(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool> {
        cx::read(Dep::AuxWindow(self.0.clone(), id.clone()));
        with_app("Windows.IsOpen", |app| Ok(is_open_in(app, &self.0, &id)))
    }
    fn set_title(&self, _ctx: &mut HostCtx<'_>, id: String, title: String) -> JsResult<()> {
        cx::ask(&self.0, Request::Window(WindowAction::SetTitle { id, title }));
        Ok(())
    }
    fn set_always_on_top(&self, _ctx: &mut HostCtx<'_>, id: String, always_on_top: bool) -> JsResult<()> {
        cx::ask(&self.0, Request::Window(WindowAction::SetAlwaysOnTop { id, always_on_top }));
        Ok(())
    }
    fn focus(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<()> {
        cx::ask(&self.0, Request::Window(WindowAction::Focus { id }));
        Ok(())
    }
    fn list(&self, _ctx: &mut HostCtx<'_>) -> JsResult<opencode_plugin_runtime::bindings::Encoded<Vec<spec::WindowInfo>>> {
        cx::read(Dep::AuxWindows(self.0.clone()));
        with_app("Windows.List", |app| {
            let (Some(mgr), Some(half)) = (app.kernel.slots.try_get(&AUX_MANAGER), app.plugins.half(&self.0)) else {
                return Ok(opencode_plugin_runtime::bindings::Encoded::Value(Vec::new()));
            };
            let items: Vec<spec::WindowInfo> = half.contribs.borrow().windows.iter().map(|c| {
                let entry = mgr.entries.get(&(self.0.clone(), c.spec.id.clone()));
                spec::WindowInfo {
                    id: c.spec.id.clone(),
                    title: entry.and_then(|e| e.phase.title()).unwrap_or(&c.spec.title).to_owned(),
                    open: entry.is_some_and(|e| e.phase.is_open()),
                    focused: entry.is_some_and(|e| e.phase.is_focused()),
                }
            }).collect();
            Ok(items.into())
        })
    }
}

/// Builds the `Windows` JS service object for VM `vmx`.
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let plugin = vmx.half.id.clone();
    win_binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(WindowsHost(plugin.clone())))?;
    // Handwritten opt-out (`rust: false`): preserves legacy `"Windows.Open: ..."` decode prefix.
    method(ctx, obj, win_binding::KEY_OPEN.as_str(), move |ctx, args| {
        let id = arg_str(ctx, args, 0)?;
        let raw = arg_val(args, 1);
        let opts: spec::WindowOpenOptions = if raw.is_nullish() {
            Default::default()
        } else {
            Data::from_val(ctx, raw).decode().map_err(|e| JsError::runtime(format!("Windows.Open: {e}")))?
        };
        cx::ask(&plugin, Request::Window(WindowAction::Open { id, opts }));
        Ok(Val::UNDEFINED)
    });
    lazy_signals(ctx, vmx, obj, win_binding::SERVICE, win_binding::SIGNALS)
}

/// Whether plugin `plugin`'s auxiliary window `id` is currently open in `app`.
pub fn is_open_in(app: &App, plugin: &str, id: &str) -> bool {
    let key = (Rc::<str>::from(plugin), id.to_owned());
    app.kernel
        .slots
        .try_get(&AUX_MANAGER)
        .and_then(|m| m.entries.get(&key))
        .is_some_and(|e| e.phase.is_open())
}

/// Applies a queued `WindowAction` from plugin `plugin` onto the owning parent `app`.
pub fn apply_action(app: &mut App, plugin: &Rc<str>, action: WindowAction, tx: &mut Tx) {
    match action {
        WindowAction::Open { id, opts } => open_window(app, plugin, &id, opts, tx),
        WindowAction::Close { id } => handle_event(app, plugin, &id, AuxWindowEvent::RequestClose, tx),
        WindowAction::SetTitle { id, title } => handle_event(app, plugin, &id, AuxWindowEvent::SetTitle(title), tx),
        WindowAction::SetAlwaysOnTop { id, always_on_top } => {
            handle_event(app, plugin, &id, AuxWindowEvent::SetAlwaysOnTop(always_on_top), tx);
        }
        WindowAction::Focus { id } => handle_event(app, plugin, &id, AuxWindowEvent::RequestFocus, tx),
        WindowAction::Withdraw { id, on_close } => {
            let key = (plugin.clone(), id.clone());
            let was_open = {
                let mgr = app.kernel.slots.get_mut(&AUX_MANAGER);
                if let Some(entry) = mgr.entries.get_mut(&key) {
                    entry.withdrawn = true;
                    if on_close.is_some() {
                        entry.pending_on_close = on_close;
                    }
                    entry.phase.is_open() || matches!(entry.phase, AuxWindowPhase::Closing { .. })
                } else {
                    false
                }
            };
            if was_open {
                handle_event(app, plugin, &id, AuxWindowEvent::RequestClose, tx);
            } else {
                app.kernel.slots.get_mut(&AUX_MANAGER).entries.remove(&key);
            }
        }
    }
}

fn find_window_spec(app: &App, plugin: &str, id: &str) -> Option<(usize, Option<u64>, spec::WindowSpec)> {
    let i = app.plugins.find(plugin)?;
    let p = &app.plugins.list[i];
    let vm_id = p.script().and_then(|s| s.vm_id());
    let spec = p
        .half
        .contribs
        .borrow()
        .windows
        .iter()
        .find(|c| c.spec.id == id)
        .map(|c| c.spec.clone())?;
    Some((i, vm_id, spec))
}

fn open_window(app: &mut App, plugin: &Rc<str>, id: &str, opts: spec::WindowOpenOptions, tx: &mut Tx) {
    let Some((_, vm_id, spec)) = find_window_spec(app, plugin, id) else {
        return;
    };
    let req = OpenRequest {
        title: opts.title.unwrap_or_else(|| spec.title.clone()),
        always_on_top: opts.always_on_top.or(spec.always_on_top).unwrap_or(false),
        click_through: opts.click_through.or(spec.click_through).unwrap_or(false),
        x: opts.x,
        y: opts.y,
        width: opts.width.unwrap_or(spec.width).clamp(64.0, 4096.0) as f32,
        height: opts.height.unwrap_or(spec.height).clamp(24.0, 4096.0) as f32,
    };
    let key = (plugin.clone(), id.to_owned());
    {
        let mgr = app.kernel.slots.get_mut(&AUX_MANAGER);
        let entry = mgr.entries.entry(key).or_insert_with(|| AuxEntry {
            vm_id,
            phase: AuxWindowPhase::Closed,
            generation: 0,
            last_render_stamp: 0,
            os_handle: None,
            app_handle: None,
            pending_on_close: None,
            withdrawn: false,
        });
        entry.vm_id = vm_id;
        entry.withdrawn = false;
    }
    handle_event(app, plugin, id, AuxWindowEvent::Open(req), tx);
}

/// Steps one auxiliary window's explicit state machine and executes emitted effects.
pub(super) fn handle_event(app: &mut App, plugin: &str, id: &str, event: AuxWindowEvent, tx: &mut Tx) {
    let key = (Rc::<str>::from(plugin), id.to_owned());
    let effects = {
        let mgr = app.kernel.slots.get_mut(&AUX_MANAGER);
        let Some(entry) = mgr.entries.get_mut(&key) else {
            return;
        };
        machine::step(&mut entry.phase, event)
    };
    run_effects(app, plugin, id, effects, tx);
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn on_os_created(
    app: &mut App,
    plugin: &str,
    id: &str,
    mailbox_key: u64,
    native: WindowHandle,
    tx: &mut Tx,
) {
    let key = (Rc::<str>::from(plugin), id.to_owned());
    let opening_ct = app.kernel.slots.get(&AUX_MANAGER).entries.get(&key).and_then(|e| match e.phase {
        AuxWindowPhase::Opening { mailbox_key: cur, click_through, .. } if cur == mailbox_key => Some(click_through),
        _ => None,
    });
    let Some(click_through) = opening_ct else {
        native.close();
        handle_event(app, plugin, id, AuxWindowEvent::Closed { mailbox_key }, tx);
        return;
    };
    if click_through && let Err(err) = native.set_click_through(true) {
        crate::plugin_host::console::push(plugin, LogLevel::Warn, &format!("Windows clickThrough failed: {err}"));
    }
    if let Some(entry) = app.kernel.slots.get_mut(&AUX_MANAGER).entries.get_mut(&key) {
        entry.os_handle = Some(native);
    }
    handle_event(app, plugin, id, AuxWindowEvent::Created { mailbox_key }, tx);
}

fn run_effects(app: &mut App, plugin: &str, id: &str, effects: Vec<AuxWindowEffect>, tx: &mut Tx) {
    let key = (Rc::<str>::from(plugin), id.to_owned());
    let mut changed = false;
    for effect in effects {
        match effect {
            AuxWindowEffect::SpawnWindow { mailbox_key, req } => {
                spawn_for_entry(app, plugin, id, mailbox_key, req, tx);
                changed = true;
            }
            AuxWindowEffect::ApplyTitle(title) => {
                if let Some(app_h) = app.kernel.slots.get(&AUX_MANAGER).entries.get(&key).and_then(|e| e.app_handle.clone()) {
                    app_h.update(move |_, aux_tx| aux_tx.set_title(title));
                }
            }
            AuxWindowEffect::ApplyAlwaysOnTop(on) => {
                if let Some(os_h) = app.kernel.slots.get(&AUX_MANAGER).entries.get(&key).and_then(|e| e.os_handle.clone()) {
                    os_h.set_always_on_top(on);
                }
            }
            AuxWindowEffect::ApplyClickThrough(on) => {
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(os_h) = app.kernel.slots.get(&AUX_MANAGER).entries.get(&key).and_then(|e| e.os_handle.clone())
                    && let Err(err) = os_h.set_click_through(on)
                {
                    crate::plugin_host::console::push(plugin, LogLevel::Warn, &format!("Windows clickThrough failed: {err}"));
                }
                #[cfg(target_arch = "wasm32")]
                let _ = on;
            }
            AuxWindowEffect::ApplyPosition(x, y) => {
                if let Some(os_h) = app.kernel.slots.get(&AUX_MANAGER).entries.get(&key).and_then(|e| e.os_handle.clone()) {
                    os_h.set_logical_position((x, y));
                }
            }
            AuxWindowEffect::ApplySize(w, h) => {
                if let Some(os_h) = app.kernel.slots.get(&AUX_MANAGER).entries.get(&key).and_then(|e| e.os_handle.clone()) {
                    os_h.resize_instant((w, h));
                }
            }
            AuxWindowEffect::ApplyFocus => {
                if let Some(os_h) = app.kernel.slots.get(&AUX_MANAGER).entries.get(&key).and_then(|e| e.os_handle.clone()) {
                    os_h.focus();
                } else if let Some(app_h) = app.kernel.slots.get(&AUX_MANAGER).entries.get(&key).and_then(|e| e.app_handle.clone()) {
                    app_h.focus();
                }
            }
            AuxWindowEffect::CloseOsWindow { mailbox_key } => {
                clear_embed_aux_wakers(app, plugin, id);
                host::clear_mailbox(mailbox_key);
                dispatch::clear_dispatched(mailbox_key);
                let handles = app
                    .kernel
                    .slots
                    .get_mut(&AUX_MANAGER)
                    .entries
                    .get_mut(&key)
                    .map(|e| (e.os_handle.take(), e.app_handle.take()));
                if let Some((os_h, app_h)) = handles {
                    if let Some(app_h) = app_h {
                        app_h.close();
                    } else if let Some(os_h) = os_h {
                        os_h.close();
                    } else {
                        handle_event(app, plugin, id, AuxWindowEvent::Closed { mailbox_key }, tx);
                    }
                }
            }
            AuxWindowEffect::FireOnClose { mailbox_key } => {
                host::clear_mailbox(mailbox_key);
                dispatch::clear_dispatched(mailbox_key);
                let (captured_cb, is_closed) = app
                    .kernel
                    .slots
                    .get_mut(&AUX_MANAGER)
                    .entries
                    .get_mut(&key)
                    .map(|e| {
                        let closed = matches!(e.phase, AuxWindowPhase::Closed);
                        if closed {
                            e.os_handle = None;
                            e.app_handle = None;
                        }
                        (e.pending_on_close.take(), closed)
                    })
                    .unwrap_or((None, true));
                if is_closed {
                    clear_embed_aux_wakers(app, plugin, id);
                }
                fire_on_close(app, plugin, id, captured_cb, tx);
                let should_remove = app
                    .kernel
                    .slots
                    .get(&AUX_MANAGER)
                    .entries
                    .get(&key)
                    .is_some_and(|e| e.withdrawn && matches!(e.phase, AuxWindowPhase::Closed));
                if should_remove {
                    app.kernel.slots.get_mut(&AUX_MANAGER).entries.remove(&key);
                }
            }
            AuxWindowEffect::EmitChanged => {
                changed = true;
            }
        }
    }
    if changed {
        tx.instant();
        crate::plugin_host::bump();
    }
}

fn clear_embed_aux_wakers(app: &mut App, plugin: &str, id: &str) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let surface_key = (Rc::<str>::from(plugin), format!("window:{id}"));
        let tabs = app
            .kernel
            .slots
            .get(&crate::plugin_host::native::embeds::EMBEDS)
            .surface_embeds
            .borrow_mut()
            .remove(&surface_key)
            .unwrap_or_default();
        for tid in tabs {
            app.workspace_panes.browser.host.set_tab_aux_waker(tid, None);
        }
        app.sync_visible_browser_tabs();
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (app, plugin, id);
}

fn spawn_for_entry(
    app: &mut App,
    plugin: &str,
    id: &str,
    mailbox_key: u64,
    req: OpenRequest,
    tx: &mut Tx,
) {
    let key = (Rc::<str>::from(plugin), id.to_owned());
    let matches_opening = app
        .kernel
        .slots
        .get(&AUX_MANAGER)
        .entries
        .get(&key)
        .is_some_and(|e| matches!(e.phase, AuxWindowPhase::Opening { mailbox_key: cur, .. } if cur == mailbox_key));
    if !matches_opening {
        return;
    }
    let Some((_, _, spec)) = find_window_spec(app, plugin, id) else {
        return;
    };
    dispatch::clear_dispatched(mailbox_key);
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !crate::headless()
            && let Some(parent_handle) = app.app_handle()
        {
            // Render initial content before opening so frame 0 paints immediately.
            render_entry(app, plugin, id, true);
            let generation = app
                .kernel
                .slots
                .get(&AUX_MANAGER)
                .entries
                .get(&key)
                .map_or(1, |e| e.generation);
            let (os_h, app_h) = host::spawn_os_window(host::SpawnParams {
                mailbox_key,
                parent_app: parent_handle,
                plugin_id: plugin.to_owned(),
                window_id: id.to_owned(),
                title: req.title,
                width: req.width,
                height: req.height,
                min_width: spec.min_width.map(|v| v as f32),
                min_height: spec.min_height.map(|v| v as f32),
                resizable: spec.resizable.unwrap_or(true),
                always_on_top: req.always_on_top,
                frameless: spec.frameless.unwrap_or(false),
                transparent: spec.transparent.unwrap_or(false),
                click_through: req.click_through,
                position: req.x.zip(req.y),
                theme: app.settings.theme.clone(),
                scheme: app.settings.scheme,
                reduced_motion: *app.appearance_state.reduced_motion,
                generation,
            });
            if let Some(entry) = app.kernel.slots.get_mut(&AUX_MANAGER).entries.get_mut(&key) {
                entry.os_handle = Some(os_h);
                entry.app_handle = Some(app_h);
            }
            // Attach the aux window waker to any ui.embed rendered during frame 0.
            attach_embed_aux_wakers(app, plugin, id);
            return;
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (req, spec, key);
    render_entry(app, plugin, id, true);
    handle_event(app, plugin, id, AuxWindowEvent::Created { mailbox_key }, tx);
}

#[cfg(not(target_arch = "wasm32"))]
fn attach_embed_aux_wakers(app: &mut App, plugin: &str, id: &str) {
    let key = (Rc::<str>::from(plugin), id.to_owned());
    let Some(app_h) = app.kernel.slots.get(&AUX_MANAGER).entries.get(&key).and_then(|e| e.app_handle.clone()) else {
        return;
    };
    let surface_key = (Rc::<str>::from(plugin), format!("window:{id}"));
    let tabs = app
        .kernel
        .slots
        .get(&crate::plugin_host::native::embeds::EMBEDS)
        .surface_embeds
        .borrow()
        .get(&surface_key)
        .cloned()
        .unwrap_or_default();
    if tabs.is_empty() {
        return;
    }
    let waker: rune::Waker = std::sync::Arc::new(move || app_h.wake());
    for tid in tabs {
        app.workspace_panes.browser.host.set_tab_aux_waker(tid, Some(waker.clone()));
    }
}

fn fire_on_close(app: &mut App, plugin: &str, id: &str, captured: Option<JsFn>, tx: &mut Tx) {
    let found = app.plugins.running().find_map(|(i, p)| {
        (&*p.half.id == plugin).then(|| {
            let f = captured.clone().or_else(|| {
                p.half
                    .contribs
                    .borrow()
                    .windows
                    .iter()
                    .find(|c| c.spec.id == id)
                    .and_then(|c| c.f("onClose").cloned())
            })?;
            Some((i, f))
        })
        .flatten()
    });
    if let Some((i, f)) = found {
        commands::spawn(app, i, &f, &[], tx);
    }
}

fn effective_dark(app: &App) -> bool {
    match app.settings.scheme {
        crate::settings::Scheme::Dark => true,
        crate::settings::Scheme::Light => false,
        crate::settings::Scheme::System => app.plugins.dark.get(),
    }
}

/// Re-renders one open auxiliary window when `force` is true or its render inputs changed.
fn render_entry(app: &mut App, plugin: &str, id: &str, force: bool) -> bool {
    let Some((i, Some(vm_id), spec)) = find_window_spec(app, plugin, id) else {
        return false;
    };
    let render_fn = app.plugins.list[i]
        .half
        .contribs
        .borrow()
        .windows
        .iter()
        .find(|c| c.spec.id == id)
        .and_then(|c| c.f("render").cloned());
    let Some(render_fn) = render_fn else {
        return false;
    };
    let key = (Rc::<str>::from(plugin), id.to_owned());
    let (mailbox_key, title, focused, width, height, prev_stamp, app_handle) = {
        let mgr = app.kernel.slots.get(&AUX_MANAGER);
        let Some(entry) = mgr.entries.get(&key) else {
            return false;
        };
        let Some(mkey) = entry.phase.mailbox_key() else {
            return false;
        };
        if !entry.phase.is_open() {
            return false;
        }
        let (w, h) = entry.phase.size().unwrap_or((spec.width as f32, spec.height as f32));
        (
            mkey,
            entry.phase.title().unwrap_or(&spec.title).to_owned(),
            entry.phase.is_focused(),
            w,
            h,
            entry.last_render_stamp,
            entry.app_handle.clone(),
        )
    };
    let p = *pal(effective_dark(app));
    let surface_key = format!("window:{id}");
    let plugins = rune::Tracked::untracked(&app.plugins);
    let reads = plugins.list[i]
        .half
        .reads
        .borrow()
        .get(&surface_key)
        .cloned()
        .unwrap_or_default();
    let mut h = std::hash::DefaultHasher::new();
    (
        plugins.list[i].half.surface_version(plugins.list[i].script()),
        p.theme,
        p.generation,
        p.dark,
        app.settings.scheme,
        *app.appearance_state.reduced_motion,
        surfaces::stamp_surface_deps(app, plugins, &reads),
        &title,
        focused,
        width.to_bits(),
        height.to_bits(),
    )
        .hash(&mut h);
    let stamp = h.finish();
    if !force && stamp == prev_stamp {
        return false;
    }
    let props = map([
        ("id", Data::String(id.to_owned())),
        ("title", Data::String(title)),
        ("focused", Data::Bool(focused)),
        ("width", Data::Number(f64::from(width))),
        ("height", Data::Number(f64::from(height))),
    ]);
    let parent_handle = app.app_handle();
    let aux_waker: Option<rune::Waker> = app_handle.as_ref().map(|h| {
        let h = h.clone();
        std::sync::Arc::new(move || h.wake()) as rune::Waker
    });
    let render_ctx = parent_handle.clone().map(|ph| (ph, aux_waker));
    let built = host::with_aux_render_context(render_ctx, || {
        let Some(script) = app.plugins.list[i].adopted_script() else {
            return rune::el();
        };
        dispatch::with_event_routing(
            script,
            mailbox_key,
            Rc::from(plugin),
            id.to_owned(),
            vm_id,
            parent_handle,
            || surfaces::render(app, &p, i, &surface_key, &render_fn, props),
        )
    });
    let generation = {
        let mgr = app.kernel.slots.get_mut(&AUX_MANAGER);
        let Some(entry) = mgr.entries.get_mut(&key) else {
            return false;
        };
        entry.generation = entry.generation.wrapping_add(1).max(1);
        entry.last_render_stamp = stamp;
        entry.generation
    };
    host::put_mailbox(mailbox_key, built);
    if let Some(app_h) = app_handle {
        let theme = app.settings.theme.clone();
        let scheme = app.settings.scheme;
        let reduced_motion = *app.appearance_state.reduced_motion;
        app_h.update(move |aux: &mut App, tx: &mut Tx| {
            aux.settings.theme = theme;
            aux.settings.scheme = scheme;
            *aux.appearance_state.reduced_motion = reduced_motion;
            tx.set_color_scheme(scheme.color_scheme());
            if let Some(cfg) = aux.kernel.slots.try_get_mut(&AUX_HOST).and_then(|s| s.config.as_mut()) {
                cfg.generation = generation;
            }
            tx.instant();
        });
    }
    true
}

/// Forces a fresh render for one open auxiliary window when `mailbox_key` matches.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn force_rerender(app: &mut App, plugin: &str, id: &str, mailbox_key: u64, _tx: &mut Tx) {
    let key = (Rc::<str>::from(plugin), id.to_owned());
    let live = app
        .kernel
        .slots
        .get(&AUX_MANAGER)
        .entries
        .get(&key)
        .is_some_and(|e| e.phase.mailbox_key() == Some(mailbox_key) && e.phase.is_open());
    if live {
        let _ = render_entry(app, plugin, id, true);
    }
}

/// Fast untracked check for whether any plugin auxiliary window is currently open.
pub fn has_open(app: &App) -> bool {
    app.kernel.slots.try_untracked(&AUX_MANAGER).is_some_and(|m| m.entries.values().any(|e| e.phase.is_open()))
}

/// Re-renders every open auxiliary window whose plugin state, theme, or props moved.
pub fn sync_renders(app: &mut App, _tx: &mut Tx) -> bool {
    if !has_open(app) {
        return false;
    }
    let open_keys: Vec<(Rc<str>, String)> = app
        .kernel
        .slots
        .untracked(&AUX_MANAGER)
        .entries
        .iter()
        .filter(|(_, e)| e.phase.is_open())
        .map(|(k, _)| k.clone())
        .collect();
    let mut changed = false;
    for (plugin, id) in open_keys {
        changed |= render_entry(app, &plugin, &id, false);
    }
    changed
}

/// Hides every open auxiliary window when the parent window hides on macOS (`CloseWindow::Hide`).
pub fn hide_all(app: &App) {
    for entry in app.kernel.slots.get(&AUX_MANAGER).entries.values() {
        if entry.phase.is_open()
            && let Some(app_h) = &entry.app_handle
        {
            app_h.hide();
        }
    }
}

/// Restores every open auxiliary window when the parent window reveals on macOS.
pub fn show_all(app: &App) {
    for entry in app.kernel.slots.get(&AUX_MANAGER).entries.values() {
        if entry.phase.is_open()
            && let Some(app_h) = &entry.app_handle
        {
            app_h.show();
        }
    }
}

/// Closes every auxiliary window owned by `plugin_id` whose VM differs from `keep_vm` (or all when `None`).
pub fn reap_plugin(app: &mut App, plugin_id: &str, keep_vm: Option<u64>) {
    let gone: Vec<(Rc<str>, String)> = app
        .kernel
        .slots
        .get(&AUX_MANAGER)
        .entries
        .iter()
        .filter(|((p, _), e)| &**p == plugin_id && (keep_vm.is_none() || e.vm_id != keep_vm))
        .map(|(k, _)| k.clone())
        .collect();
    if gone.is_empty() {
        return;
    }
    for key in gone {
        clear_embed_aux_wakers(app, &key.0, &key.1);
        if let Some(mut entry) = app.kernel.slots.get_mut(&AUX_MANAGER).entries.remove(&key) {
            if let Some(mkey) = entry.phase.mailbox_key() {
                host::clear_mailbox(mkey);
                dispatch::clear_dispatched(mkey);
            }
            if let Some(app_h) = entry.app_handle.take() {
                app_h.close();
            } else if let Some(os_h) = entry.os_handle.take() {
                os_h.close();
            }
        }
    }
    crate::plugin_host::bump();
}

/// Closes every auxiliary window spawned by this parent window (on parent close/quit).
pub fn close_all(app: &mut App) {
    let entries = std::mem::take(&mut app.kernel.slots.get_mut(&AUX_MANAGER).entries);
    for ((plugin, id), mut entry) in entries {
        clear_embed_aux_wakers(app, &plugin, &id);
        if let Some(mkey) = entry.phase.mailbox_key() {
            host::clear_mailbox(mkey);
            dispatch::clear_dispatched(mkey);
        }
        if let Some(app_h) = entry.app_handle.take() {
            app_h.close();
        } else if let Some(os_h) = entry.os_handle.take() {
            os_h.close();
        }
    }
}

/// Version hash for `Dep::AuxWindow(plugin, id)`.
pub fn version(app: &App, plugin: &str, id: &str) -> u64 {
    let key = (Rc::<str>::from(plugin), id.to_owned());
    app.kernel.slots.get(&AUX_MANAGER).entries.get(&key).map_or(0, |e| e.phase.version_hash())
}

/// Version hash for `Dep::AuxWindows(plugin)` (`Windows:List`).
pub fn list_version(app: &App, plugin: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let mgr = app.kernel.slots.get(&AUX_MANAGER);
    if let Some(half) = app.plugins.half(plugin) {
        for c in &half.contribs.borrow().windows {
            c.spec.id.hash(&mut h);
            c.spec.title.hash(&mut h);
            let key = (Rc::<str>::from(plugin), c.spec.id.clone());
            mgr.entries.get(&key).map_or(0, |e| e.phase.version_hash()).hash(&mut h);
        }
    }
    h.finish()
}

/// Per-plugin auxiliary window state hashes for `Windows.Changed`.
pub fn changes(app: &App, plugin: &str) -> Vec<(String, u64)> {
    let mgr = app.kernel.slots.get(&AUX_MANAGER);
    let Some(half) = app.plugins.half(plugin) else {
        return Vec::new();
    };
    half.contribs
        .borrow()
        .windows
        .iter()
        .map(|c| {
            let key = (Rc::<str>::from(plugin), c.spec.id.clone());
            let v = mgr.entries.get(&key).map_or(0, |e| e.phase.version_hash());
            (c.spec.id.clone(), v)
        })
        .collect()
}
