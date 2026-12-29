//! `ctx:AddWindow` contribution and `Windows` service: floating / auxiliary Rune windows
//! owned by individual plugins (enabling Dynamic Island, floating status HUDs, and
//! mini-windows such as `opencode-island`).
//!
//! On `wasm32`, browsers cannot open auxiliary OS windows, so this module exposes zero-sized
//! no-op stubs and omits `dispatch`, `host`, and `machine`.

#[cfg(not(target_arch = "wasm32"))]
mod dispatch;
#[cfg(not(target_arch = "wasm32"))]
mod host;
#[cfg(not(target_arch = "wasm32"))]
pub mod machine;

#[cfg(not(target_arch = "wasm32"))]
pub use host::{
    AUX_EDITORS, AUX_HOST, aux_live_scale, aux_render_context, forward_requests,
    get_or_seed_aux_editor, is_aux, key_aux_editor_to_parent, parent_app, set_aux_focused_embed,
    submit_aux_editor_to_parent, sync_aux_editor_to_parent,
};
#[cfg(not(target_arch = "wasm32"))]
pub use machine::{AuxWindowEffect, AuxWindowEvent, AuxWindowPhase, OpenRequest};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::BTreeMap;
    use std::hash::{Hash, Hasher};
    use std::rc::Rc;

    use opencode_plugin_runtime::bindings::services::windows as win_binding;
    use opencode_plugin_runtime::js::{
        Data, HostCtx, JsError, JsFn, JsResult, Val, arg_str, arg_val, map, method,
    };
    use opencode_plugin_spec as spec;
    use rune::{AppHandle, Tx, WindowHandle};
    use rune_psychoscript::LogLevel;

    use super::{
        AUX_HOST, AuxWindowEffect, AuxWindowEvent, AuxWindowPhase, OpenRequest, dispatch, host,
        machine,
    };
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
    #[derive(Default)]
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

    fn entry_key(plugin: &str, id: &str) -> (Rc<str>, String) {
        (Rc::<str>::from(plugin), id.to_owned())
    }

    fn entry_ref<'a>(app: &'a App, key: &(Rc<str>, String)) -> Option<&'a AuxEntry> {
        app.kernel.slots.get(&AUX_MANAGER).entries.get(key)
    }

    fn os_handle(app: &App, key: &(Rc<str>, String)) -> Option<WindowHandle> {
        entry_ref(app, key).and_then(|e| e.os_handle.clone())
    }

    fn with_os_handle(app: &App, key: &(Rc<str>, String), f: impl FnOnce(WindowHandle)) {
        if let Some(os_h) = os_handle(app, key) {
            f(os_h);
        }
    }

    fn apply_click_through(plugin: &str, os_h: &WindowHandle, on: bool) {
        if let Err(err) = os_h.set_click_through(on) {
            crate::plugin_host::console::push(plugin, LogLevel::Warn, &format!("Windows clickThrough failed: {err}"));
        }
    }

    fn app_handle(app: &App, key: &(Rc<str>, String)) -> Option<AppHandle<App>> {
        entry_ref(app, key).and_then(|e| e.app_handle.clone())
    }

    fn app_waker(app_h: &AppHandle<App>) -> rune::Waker {
        let h = app_h.clone();
        std::sync::Arc::new(move || h.wake())
    }

    fn entry_mut<'a>(app: &'a mut App, key: &(Rc<str>, String)) -> Option<&'a mut AuxEntry> {
        app.kernel.slots.get_mut(&AUX_MANAGER).entries.get_mut(key)
    }

    /// Borrowed lookup of `(plugin, id)`: a scan of the few tracked aux windows, so version checks
    /// and `Windows:List` skip building an owned `(Rc<str>, String)` key (two heap allocs) per call.
    fn find_entry<'a>(mgr: &'a AuxWindowManager, plugin: &str, id: &str) -> Option<&'a AuxEntry> {
        mgr.entries.iter().find(|((p, i), _)| &**p == plugin && i == id).map(|(_, e)| e)
    }

    fn entry_version(mgr: &AuxWindowManager, plugin: &str, id: &str) -> u64 {
        find_entry(mgr, plugin, id).map_or(0, |e| e.phase.version_hash())
    }

    fn clear_mailbox_state(mailbox_key: u64) {
        host::clear_mailbox(mailbox_key);
        dispatch::clear_dispatched(mailbox_key);
    }

    fn close_handles(app_h: Option<AppHandle<App>>, os_h: Option<WindowHandle>) -> bool {
        if let Some(app_h) = app_h {
            app_h.close();
            true
        } else if let Some(os_h) = os_h {
            os_h.close();
            true
        } else {
            false
        }
    }

    struct WindowsHost(Rc<str>);

    impl WindowsHost {
        fn ask(&self, action: WindowAction) -> JsResult<()> {
            cx::ask(&self.0, Request::Window(action));
            Ok(())
        }
    }

    impl win_binding::Service for WindowsHost {
        fn close(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<()> {
            self.ask(WindowAction::Close { id })
        }
        fn is_open(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<bool> {
            cx::read(Dep::AuxWindow(self.0.clone(), id.clone()));
            with_app("Windows.IsOpen", |app| Ok(is_open_in(app, &self.0, &id)))
        }
        fn set_title(&self, _ctx: &mut HostCtx<'_>, id: String, title: String) -> JsResult<()> {
            self.ask(WindowAction::SetTitle { id, title })
        }
        fn set_always_on_top(&self, _ctx: &mut HostCtx<'_>, id: String, always_on_top: bool) -> JsResult<()> {
            self.ask(WindowAction::SetAlwaysOnTop { id, always_on_top })
        }
        fn focus(&self, _ctx: &mut HostCtx<'_>, id: String) -> JsResult<()> {
            self.ask(WindowAction::Focus { id })
        }
        fn list(&self, _ctx: &mut HostCtx<'_>) -> JsResult<opencode_plugin_runtime::bindings::Encoded<Vec<spec::WindowInfo>>> {
            cx::read(Dep::AuxWindows(self.0.clone()));
            with_app("Windows.List", |app| {
                let (Some(mgr), Some(half)) = (app.kernel.slots.try_get(&AUX_MANAGER), app.plugins.half(&self.0)) else {
                    return Ok(opencode_plugin_runtime::bindings::Encoded::Value(Vec::new()));
                };
                let items: Vec<spec::WindowInfo> = half.contribs.borrow().windows.iter().map(|c| {
                    let entry = find_entry(mgr, &self.0, &c.spec.id);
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
        fn displays(&self, _ctx: &mut HostCtx<'_>) -> JsResult<opencode_plugin_runtime::bindings::Encoded<Vec<spec::DisplayInfo>>> {
            let items: Vec<spec::DisplayInfo> = rune::displays()
                .into_iter()
                .map(|d| {
                    let ((wx, wy), (ww, wh)) = d.work_area();
                    spec::DisplayInfo {
                        name: d.name,
                        x: f64::from(d.position.0),
                        y: f64::from(d.position.1),
                        width: f64::from(d.size.0),
                        height: f64::from(d.size.1),
                        work_x: f64::from(wx),
                        work_y: f64::from(wy),
                        work_width: f64::from(ww),
                        work_height: f64::from(wh),
                        scale: d.scale,
                        primary: d.primary,
                    }
                })
                .collect();
            Ok(items.into())
        }
        fn parent_bounds(&self, _ctx: &mut HostCtx<'_>) -> JsResult<opencode_plugin_runtime::bindings::Encoded<Option<spec::WindowBounds>>> {
            with_app("Windows.ParentBounds", |app| {
                let bounds = crate::windows::handle(&app.window.id)
                    .and_then(|h| h.placement())
                    .map(|p| spec::WindowBounds {
                        x: f64::from(p.position.0),
                        y: f64::from(p.position.1),
                        width: f64::from(p.content_size.0),
                        height: f64::from(p.content_size.1),
                        scale: p.scale,
                    });
                Ok(bounds.into())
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
        app.kernel.slots.try_get(&AUX_MANAGER).and_then(|m| find_entry(m, plugin, id)).is_some_and(|e| e.phase.is_open())
    }

    /// Applies a queued `WindowAction` from plugin `plugin` onto the owning parent `app`.
    pub fn apply_action(app: &mut App, plugin: &Rc<str>, action: WindowAction, tx: &mut Tx) {
        let (id, ev) = match action {
            WindowAction::Open { id, opts } => return open_window(app, plugin, &id, opts, tx),
            WindowAction::Close { id } => (id, AuxWindowEvent::RequestClose),
            WindowAction::SetTitle { id, title } => (id, AuxWindowEvent::SetTitle(title)),
            WindowAction::SetAlwaysOnTop { id, always_on_top } => (id, AuxWindowEvent::SetAlwaysOnTop(always_on_top)),
            WindowAction::Focus { id } => (id, AuxWindowEvent::RequestFocus),
            WindowAction::Withdraw { id, on_close } => {
                let key = (plugin.clone(), id.clone());
                let was_open = entry_mut(app, &key).is_some_and(|entry| {
                    entry.withdrawn = true;
                    if on_close.is_some() {
                        entry.pending_on_close = on_close;
                    }
                    entry.phase.is_open() || matches!(entry.phase, AuxWindowPhase::Closing { .. })
                });
                if was_open {
                    (id, AuxWindowEvent::RequestClose)
                } else {
                    app.kernel.slots.get_mut(&AUX_MANAGER).entries.remove(&key);
                    return;
                }
            }
        };
        handle_event(app, plugin, &id, ev, tx);
    }

    fn find_window_spec(app: &App, plugin: &str, id: &str) -> Option<(usize, Option<u64>, spec::WindowSpec, Option<JsFn>)> {
        let i = app.plugins.find(plugin)?;
        let p = &app.plugins.list[i];
        let (spec, render_fn) = p.half.contribs.borrow().windows.iter()
            .find(|c| c.spec.id == id)
            .map(|c| (c.spec.clone(), c.f("render").cloned()))?;
        Some((i, p.script().and_then(|s| s.vm_id()), spec, render_fn))
    }

    fn open_window(app: &mut App, plugin: &Rc<str>, id: &str, opts: spec::WindowOpenOptions, tx: &mut Tx) {
        let Some((_, vm_id, spec, _)) = find_window_spec(app, plugin, id) else {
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
        let entry = app.kernel.slots.get_mut(&AUX_MANAGER).entries.entry(key).or_default();
        entry.vm_id = vm_id;
        entry.withdrawn = false;
        handle_event(app, plugin, id, AuxWindowEvent::Open(req), tx);
    }

    /// Steps one auxiliary window's explicit state machine and executes emitted effects.
    pub(super) fn handle_event(app: &mut App, plugin: &str, id: &str, event: AuxWindowEvent, tx: &mut Tx) {
        let key = entry_key(plugin, id);
        let Some(effects) = entry_mut(app, &key).map(|entry| machine::step(&mut entry.phase, event)) else {
            return;
        };
        run_effects(app, plugin, id, effects, tx);
    }

    pub(super) fn on_os_created(
        app: &mut App,
        plugin: &str,
        id: &str,
        mailbox_key: u64,
        native: WindowHandle,
        tx: &mut Tx,
    ) {
        let key = entry_key(plugin, id);
        let opening_ct = entry_ref(app, &key).and_then(|e| match &e.phase {
            AuxWindowPhase::Opening { mailbox_key: cur, attrs, .. } if *cur == mailbox_key => Some(attrs.click_through),
            _ => None,
        });
        let Some(click_through) = opening_ct else {
            native.close();
            handle_event(app, plugin, id, AuxWindowEvent::Closed { mailbox_key }, tx);
            return;
        };
        if click_through {
            apply_click_through(plugin, &native, true);
        }
        if let Some(entry) = entry_mut(app, &key) {
            entry.os_handle = Some(native);
        }
        handle_event(app, plugin, id, AuxWindowEvent::Created { mailbox_key }, tx);
    }

    fn run_effects(app: &mut App, plugin: &str, id: &str, effects: Vec<AuxWindowEffect>, tx: &mut Tx) {
        let key = entry_key(plugin, id);
        let mut changed = false;
        for effect in effects {
            match effect {
                AuxWindowEffect::SpawnWindow { mailbox_key, req } => {
                    spawn_for_entry(app, plugin, id, mailbox_key, req, tx);
                    changed = true;
                }
                AuxWindowEffect::ApplyTitle(title) => {
                    if let Some(h) = app_handle(app, &key) {
                        h.update(move |_, aux_tx| aux_tx.set_title(title));
                    }
                }
                AuxWindowEffect::ApplyAlwaysOnTop(on) => with_os_handle(app, &key, |h| h.set_always_on_top(on)),
                AuxWindowEffect::ApplyClickThrough(on) => with_os_handle(app, &key, |h| apply_click_through(plugin, &h, on)),
                AuxWindowEffect::ApplyPosition(x, y) => with_os_handle(app, &key, |h| h.set_logical_position((x, y))),
                AuxWindowEffect::ApplySize(w, h) => with_os_handle(app, &key, |os_h| os_h.resize_instant((w, h))),
                AuxWindowEffect::ApplyFocus => {
                    if let Some(os_h) = os_handle(app, &key) {
                        os_h.focus();
                    } else if let Some(app_h) = app_handle(app, &key) {
                        app_h.focus();
                    }
                }
                AuxWindowEffect::CloseOsWindow { mailbox_key } => {
                    sync_embed_aux_wakers(app, plugin, id, false);
                    clear_mailbox_state(mailbox_key);
                    if let Some((os_h, app_h)) = entry_mut(app, &key).map(|e| (e.os_handle.take(), e.app_handle.take()))
                        && !close_handles(app_h, os_h)
                    {
                        handle_event(app, plugin, id, AuxWindowEvent::Closed { mailbox_key }, tx);
                    }
                }
                AuxWindowEffect::FireOnClose { mailbox_key } => {
                    clear_mailbox_state(mailbox_key);
                    let (captured_cb, is_closed) = entry_mut(app, &key)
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
                        sync_embed_aux_wakers(app, plugin, id, false);
                    }
                    fire_on_close(app, plugin, id, captured_cb, tx);
                    if entry_ref(app, &key).is_some_and(|e| e.withdrawn && matches!(e.phase, AuxWindowPhase::Closed)) {
                        app.kernel.slots.get_mut(&AUX_MANAGER).entries.remove(&key);
                    }
                }
                AuxWindowEffect::EmitChanged => changed = true,
            }
        }
        if changed {
            tx.instant();
            crate::plugin_host::bump();
        }
    }

    fn sync_embed_aux_wakers(app: &mut App, plugin: &str, id: &str, attach: bool) {
        let surface_key = (Rc::<str>::from(plugin), format!("window:{id}"));
        let embeds = &app.kernel.slots.get(&crate::plugin_host::native::embeds::EMBEDS).surface_embeds;
        let tabs = if attach {
            embeds.borrow().get(&surface_key).cloned()
        } else {
            embeds.borrow_mut().remove(&surface_key)
        }
        .unwrap_or_default();
        let waker = if attach {
            if tabs.is_empty() {
                return;
            }
            let Some(app_h) = app_handle(app, &entry_key(plugin, id)) else { return };
            Some(app_waker(&app_h))
        } else {
            None
        };
        for tid in tabs {
            app.workspace_panes.browser.host.set_tab_aux_waker(tid, waker.clone());
        }
        if !attach {
            app.sync_visible_browser_tabs();
        }
    }

    fn spawn_for_entry(
        app: &mut App,
        plugin: &str,
        id: &str,
        mailbox_key: u64,
        req: OpenRequest,
        tx: &mut Tx,
    ) {
        let key = entry_key(plugin, id);
        let matches_opening = entry_ref(app, &key)
            .is_some_and(|e| matches!(e.phase, AuxWindowPhase::Opening { mailbox_key: cur, .. } if cur == mailbox_key));
        if !matches_opening {
            return;
        }
        let Some((_, _, spec, _)) = find_window_spec(app, plugin, id) else {
            return;
        };
        dispatch::clear_dispatched(mailbox_key);
        if !crate::headless()
            && let Some(parent_handle) = app.app_handle()
        {
            // Render initial content before opening so frame 0 paints immediately.
            render_entry(app, plugin, id, true);
            let generation = entry_ref(app, &key).map_or(1, |e| e.generation);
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
                text_renderer: app.settings.text_renderer,
                families: crate::appearance::intern_families(&app.settings),
                generation,
            });
            if let Some(entry) = entry_mut(app, &key) {
                entry.os_handle = Some(os_h);
                entry.app_handle = Some(app_h);
            }
            // Attach the aux window waker to any ui.embed rendered during frame 0.
            sync_embed_aux_wakers(app, plugin, id, true);
            return;
        }
        render_entry(app, plugin, id, true);
        handle_event(app, plugin, id, AuxWindowEvent::Created { mailbox_key }, tx);
    }

    fn fire_on_close(app: &mut App, plugin: &str, id: &str, captured: Option<JsFn>, tx: &mut Tx) {
        let found = app.plugins.running().find_map(|(i, p)| {
            (&*p.half.id == plugin).then(|| {
                let f = captured.clone().or_else(|| {
                    p.half.contribs.borrow().windows.iter().find(|c| c.spec.id == id).and_then(|c| c.f("onClose").cloned())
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
        let Some((i, Some(vm_id), spec, Some(render_fn))) = find_window_spec(app, plugin, id) else {
            return false;
        };
        let key = entry_key(plugin, id);
        let (mailbox_key, title, focused, width, height, prev_stamp, app_handle) = {
            let Some(entry) = entry_ref(app, &key).filter(|e| e.phase.is_open()) else { return false };
            let Some(mkey) = entry.phase.mailbox_key() else { return false };
            let (w, h) = entry.phase.size().unwrap_or((spec.width as f32, spec.height as f32));
            let title = entry.phase.title().unwrap_or(&spec.title).to_owned();
            (mkey, title, entry.phase.is_focused(), w, h, entry.last_render_stamp, entry.app_handle.clone())
        };
        let p = *pal(effective_dark(app));
        let surface_key = format!("window:{id}");
        let plugins = rune::Tracked::untracked(&app.plugins);
        let reads = plugins.list[i].half.reads.borrow().get(&surface_key).cloned().unwrap_or_default();
        let text_renderer = app.settings.text_renderer;
        let font_smoothing = crate::text_rendering::effective_mode(text_renderer, app.hardware_gpu());
        let mut h = std::hash::DefaultHasher::new();
        (
            plugins.list[i].half.surface_version(plugins.list[i].script()),
            p.theme, p.generation, p.dark, app.settings.scheme, *app.appearance_state.reduced_motion,
            surfaces::stamp_surface_deps(app, plugins, &reads),
            &title, focused, width.to_bits(), height.to_bits(),
        )
            .hash(&mut h);
        (
            text_renderer,
            font_smoothing,
            app.settings.ui_font,
            &app.settings.ui_font_name,
            app.settings.code_font,
            &app.settings.code_font_name,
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
        let aux_waker = app_handle.as_ref().map(app_waker);
        let render_ctx = parent_handle.clone().map(|ph| (ph, aux_waker));
        let built = host::with_aux_render_context(render_ctx, || {
            let Some(script) = app.plugins.list[i].adopted_script().and_then(crate::plugin_host::runtime::engine::as_script) else {
                return rune::el();
            };
            dispatch::with_event_routing(script, mailbox_key, Rc::from(plugin), id.to_owned(), vm_id, parent_handle, || {
                surfaces::render(app, &p, i, &surface_key, &render_fn, props)
            })
        });
        let generation = {
            let Some(entry) = entry_mut(app, &key) else {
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
            let font_families = crate::settings::families(&app.settings);
            app_h.update(move |aux: &mut App, tx: &mut Tx| {
                aux.settings.theme = theme;
                aux.settings.scheme = scheme;
                aux.settings.text_renderer = text_renderer;
                *aux.appearance_state.reduced_motion = reduced_motion;
                tx.set_color_scheme(scheme.color_scheme());
                let _ = crate::text_rendering::poll(aux, tx);
                if let Some(cfg) = aux.kernel.slots.try_get_mut(&AUX_HOST).and_then(|s| s.config.as_mut()) {
                    if cfg.families != font_families {
                        cfg.families.clone_from(&font_families);
                        tx.set_font_families(font_families.0, font_families.1);
                    }
                    cfg.generation = generation;
                }
                tx.instant();
            });
        }
        true
    }

    /// Forces a fresh render for one open auxiliary window when `mailbox_key` matches.
    pub(super) fn force_rerender(app: &mut App, plugin: &str, id: &str, mailbox_key: u64, _tx: &mut Tx) {
        let key = entry_key(plugin, id);
        if entry_ref(app, &key).is_some_and(|e| e.phase.mailbox_key() == Some(mailbox_key) && e.phase.is_open()) {
            render_entry(app, plugin, id, true);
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
        let open_keys: Vec<(Rc<str>, String)> = app.kernel.slots.untracked(&AUX_MANAGER).entries.iter()
            .filter(|(_, e)| e.phase.is_open())
            .map(|(k, _)| k.clone())
            .collect();
        let mut changed = false;
        for (plugin, id) in open_keys {
            changed |= render_entry(app, &plugin, &id, false);
        }
        changed
    }

    fn for_each_open_app(app: &App, mut f: impl FnMut(&AppHandle<App>)) {
        for entry in app.kernel.slots.get(&AUX_MANAGER).entries.values() {
            if entry.phase.is_open()
                && let Some(app_h) = &entry.app_handle
            {
                f(app_h);
            }
        }
    }

    /// Hides every open auxiliary window when the parent window hides on macOS (`CloseWindow::Hide`).
    pub fn hide_all(app: &App) {
        for_each_open_app(app, |h| h.hide());
    }

    /// Restores every open auxiliary window when the parent window reveals on macOS.
    pub fn show_all(app: &App) {
        for_each_open_app(app, |h| h.show());
    }

    fn teardown_entry(app: &mut App, plugin: &str, id: &str, mut entry: AuxEntry) {
        sync_embed_aux_wakers(app, plugin, id, false);
        if let Some(mkey) = entry.phase.mailbox_key() {
            clear_mailbox_state(mkey);
        }
        close_handles(entry.app_handle.take(), entry.os_handle.take());
    }

    /// Closes every auxiliary window owned by `plugin_id` whose VM differs from `keep_vm` (or all when `None`).
    pub fn reap_plugin(app: &mut App, plugin_id: &str, keep_vm: Option<u64>) {
        let gone: Vec<(Rc<str>, String)> = app.kernel.slots.get(&AUX_MANAGER).entries.iter()
            .filter(|((p, _), e)| &**p == plugin_id && (keep_vm.is_none() || e.vm_id != keep_vm))
            .map(|(k, _)| k.clone())
            .collect();
        if gone.is_empty() {
            return;
        }
        for key in gone {
            if let Some(entry) = app.kernel.slots.get_mut(&AUX_MANAGER).entries.remove(&key) {
                teardown_entry(app, &key.0, &key.1, entry);
            }
        }
        crate::plugin_host::bump();
    }

    /// Closes every auxiliary window spawned by this parent window (on parent close/quit).
    pub fn close_all(app: &mut App) {
        if app.kernel.slots.try_untracked(&AUX_MANAGER).is_none_or(|m| m.entries.is_empty()) {
            return;
        }
        let entries = std::mem::take(&mut app.kernel.slots.get_mut(&AUX_MANAGER).entries);
        for ((plugin, id), entry) in entries {
            teardown_entry(app, &plugin, &id, entry);
        }
    }

    /// Version hash for `Dep::AuxWindow(plugin, id)`.
    pub fn version(app: &App, plugin: &str, id: &str) -> u64 {
        entry_version(app.kernel.slots.get(&AUX_MANAGER), plugin, id)
    }

    /// Version hash for `Dep::AuxWindows(plugin)` (`Windows:List`).
    pub fn list_version(app: &App, plugin: &str) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        let mgr = app.kernel.slots.get(&AUX_MANAGER);
        if let Some(half) = app.plugins.half(plugin) {
            for c in &half.contribs.borrow().windows {
                c.spec.id.hash(&mut h);
                c.spec.title.hash(&mut h);
                entry_version(mgr, plugin, &c.spec.id).hash(&mut h);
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
        half.contribs.borrow().windows.iter()
            .map(|c| (c.spec.id.clone(), entry_version(mgr, plugin, &c.spec.id)))
            .collect()
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    AUX_MANAGER, WindowAction, apply_action, build, changes, close_all,
    has_open, hide_all, is_open_in, list_version, reap_plugin, show_all, sync_renders, version,
};
#[cfg(not(target_arch = "wasm32"))]
use native::{force_rerender, handle_event, on_os_created};

#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_arch = "wasm32")]
pub use web::{
    AUX_EDITORS, AUX_HOST, AUX_MANAGER, WindowAction, apply_action, aux_render_context, forward_requests,
    has_open, hide_all, is_aux, is_open_in, list_version, reap_plugin, show_all,
    version,
};
