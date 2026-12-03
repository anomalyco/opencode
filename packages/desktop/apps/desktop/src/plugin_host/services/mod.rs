//! The contract's host services, as `ctx.GetService(name)` returns them. Each is a JS object of
//! methods built once per VM; its signals (`Sessions.Changed`) are made lazily on first read via
//! accessor getters, so the host fires only what a plugin listens to. Reads in a render record
//! what they read ([`super::cx::read`]); changes are queued ([`super::cx::ask`]) and carried
//! out after the entry.

pub(super) mod app;
pub mod app_meta;
pub mod askpass;
pub mod audio;
pub mod browser_contract;
pub mod comments;
pub mod composer_state;
pub mod diag;
mod i18n;
pub mod images;
mod net;
pub mod notifications;
#[cfg(feature = "office")]
mod office;
mod plugins;
pub mod power;
pub mod process;
mod qr;
mod secrets;
pub(crate) mod session;
pub(crate) mod session_peer;
pub mod store;
pub(crate) mod tabs;
pub mod timeline;
pub(crate) mod ui;
mod updater;
pub mod video;
mod watch;
pub mod websocket;
pub mod workspace;
mod workspace_fs;

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune_psychoscript::Host;

#[allow(unused_imports)]
pub use opencode_plugin_runtime::js::{
    self, Completer, Data, DirectArgs, HostCtx, JsError, JsFn, JsObj, JsResult, JsVal, Record,
    Val, arg_bool, arg_bytes, arg_data, arg_decode, arg_f64, arg_fn, arg_i64, arg_obj,
    arg_opt_bool, arg_opt_bytes, arg_opt_decode, arg_opt_f64, arg_opt_fn, arg_opt_i64,
    arg_opt_str, arg_opt_u64, arg_str, arg_str_vec, arg_u64, arg_val, async_method,
    bind_async_method, bytes_of, call_fn_val, data_to_val, fire_signal, json_to_data,
    json_to_val, make_bytes, map, method, record, snapshot, val_to_data,
};

use super::cx::{self, Dep};
use super::plugin::{Half, Kind};
use super::vm::Vmx;
use crate::App;

pub use i18n::locale_changed;
pub use session::session_version;
pub(crate) use session::CachedUsage;
pub use store::store_version;
pub use watch::{fire_watched, sync_editor_watches};
pub(crate) use watch::SessionInputs;

/// Services later packages bring, and which.
const PENDING: &[(&str, &str)] = &[];

/// Window-half-only services.
const WINDOW_ONLY: &[&str] = &[
    "Popover", "Dialog", "Menu", "Layout", "Links", "Commands", "Diff", "Office", "Browser",
    "Embeds", "Windows", "Composer", "Images", "Tabs", "Video", "Audio", "Timeline", "Comments",
];

/// App-half-only services.
const APP_ONLY: &[&str] = &["Askpass"];

pub use opencode_plugin_runtime::contribs::Held;

/// Per-VM cache of built host service objects, stored in `Session` user data.
#[derive(Default)]
struct ServiceCache(HashMap<String, JsObj>);

/// Lets go of what a half's VMs other than `keep_vm` started or hold: processes, display locks
/// and prompt endpoints (the half turned off, failed or reloaded).
pub fn reap(half: &Half, keep_vm: Option<u64>) {
    process::reap(half, keep_vm);
    websocket::reap(half, keep_vm);
    workspace::reap(half, keep_vm);
    half.bytes_stash.reap(keep_vm);
    app_meta::reap_plugin_badge(Rc::as_ptr(&half.token) as usize, keep_vm);
    let gone: Vec<Held> = {
        let mut held = half.held.borrow_mut();
        let (keep, gone): (Vec<_>, Vec<_>) =
            held.drain(..).partition(|(vm, _)| Some(*vm) == keep_vm);
        *held = keep;
        gone.into_iter().map(|(_, h)| h).collect()
    };
    for h in gone {
        match h {
            Held::Power(id) => power::release(id),
            Held::Askpass(id) => askpass::close(id),
        }
    }
}

/// `ctx.GetService(name)`, built once per VM.
pub fn get_service(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, name: &str) -> JsResult<Val> {
    if ctx.with_user_data::<ServiceCache, _>(|_| ()).is_none() {
        ctx.set_user_data(ServiceCache::default());
    }
    let cached = ctx
        .with_user_data::<ServiceCache, _>(|c| c.0.get(name).cloned())
        .flatten();
    if let Some(found) = cached {
        return Ok(found.val(ctx));
    }
    if vmx.half.kind == Kind::App && WINDOW_ONLY.contains(&name) {
        return Err(JsError::runtime(format!(
            "{name} is a window service: the app half has no window"
        )));
    }
    if vmx.half.kind == Kind::Window && APP_ONLY.contains(&name) {
        return Err(JsError::runtime(format!(
            "{name} is an app service: get it in the app half (app.js)"
        )));
    }
    let obj = ctx.new_object(8);
    match name {
        "Sessions" | "Models" | "Server" | "Servers" | "Theme" => {
            session::build(ctx, vmx, name, obj)?
        }
        "Http" => net::build(ctx, vmx, name, obj)?,
        "Workspace" => {
            net::build(ctx, vmx, name, obj)?;
            workspace::build(ctx, vmx, obj)?;
            workspace_fs::build(ctx, vmx, obj)?;
            super::native::build(ctx, vmx, name, obj)?;
        }
        "Secrets" => secrets::build(ctx, vmx, obj)?,
        "WebSocket" => websocket::build(ctx, vmx, obj)?,
        "Plugins" => plugins::build(ctx, vmx, obj)?,
        "Process" => process::build(ctx, vmx, obj)?,
        "Store" | "Contracts" | "Console" => store::build(ctx, vmx, name, obj)?,
        "Diagnostics" => diag::build(ctx, vmx, obj)?,
        "Power" => power::build(ctx, vmx, obj)?,
        "Qr" => qr::build(ctx, vmx, obj)?,
        "Askpass" => askpass::build(ctx, vmx, obj)?,
        "Toast" | "Popover" | "Dialog" | "Menu" | "Layout" | "Links" | "Commands"
        | "Notifications" => ui::build(ctx, vmx, name, obj)?,
        "Tabs" => tabs::build(ctx, vmx, obj)?,
        "App" | "System" => app::build(ctx, vmx, name, obj)?,
        "I18n" => i18n::build(ctx, vmx, obj)?,
        "Updater" => updater::build(ctx, vmx, obj)?,
        "Images" => images::build(ctx, vmx, obj)?,
        "Video" => video::build(ctx, vmx, obj)?,
        "Audio" => audio::build(ctx, vmx, obj)?,
        #[cfg(feature = "office")]
        "Office" => office::build(ctx, vmx, obj)?,
        "Diff" | "Terminal" | "Browser" | "Embeds" | "Composer" => {
            super::native::build(ctx, vmx, name, obj)?
        }
        "Windows" => super::aux_windows::build(ctx, vmx, obj)?,
        "Timeline" => timeline::build(ctx, vmx, obj)?,
        "Comments" => comments::build(ctx, vmx, obj)?,
        _ => {
            let why = PENDING.iter().find(|(n, _)| *n == name).map_or_else(
                || format!("there is no service {name:?}"),
                |(_, pkg)| format!("{name} isn't in this app yet ({pkg} brings it)"),
            );
            return Err(JsError::runtime(why));
        }
    }
    if let Some(pin) = JsObj::pin(ctx, obj) {
        ctx.with_user_data_mut::<ServiceCache, _>(|c| {
            c.0.insert(name.to_owned(), pin);
        });
    }
    Ok(obj)
}

/// Alias matching `bridge::ctx`'s call site `services::get`.
pub use get_service as get;

/// Registers host-level async functions that require `&mut Host` during VM setup
/// (`Process` runtime handles and native services).
pub fn asyncs(host: &mut Host<'_>, obj: Val, half: &Rc<Half>) -> JsResult<()> {
    process::asyncs(host, obj, half)?;
    super::native::asyncs(host, obj)
}

/// A host signal: created via `vmx.script_signal`, pinned in `vmx.half.signals` under `name`.
pub fn make_signal(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, name: &str) -> JsResult<Val> {
    let key = (vmx.vm.get(), name.to_owned());
    if let Some(s) = vmx.half.signals.borrow().get(&key) {
        return Ok(s.val(ctx));
    }
    let sig_fn = vmx.script_signal.val(ctx);
    let s = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let pin = JsVal::pin(ctx, s)
        .ok_or_else(|| JsError::runtime(format!("failed to pin host signal {name}")))?;
    vmx.half.signals.borrow_mut().insert(key, pin);
    Ok(s)
}

/// Alias matching existing callers of `services::signal`.
pub use make_signal as signal;

/// Installs lazy accessor getters for signal fields (`Changed`, ...) on `obj`: reading a
/// signal for the first time allocates it, baselines its watcher, and replaces the getter with
/// the cached signal object.
const LAZY_SIGNALS_JS: &str = r#"
return (function(obj, names, make) {
  for (let i = 0; i < names.length; i++) {
    const key = names[i];
    Object.defineProperty(obj, key, {
      enumerable: true,
      configurable: true,
      get() {
        const sig = make(key);
        Object.defineProperty(obj, key, {
          value: sig,
          enumerable: true,
          writable: true,
          configurable: true,
        });
        return sig;
      },
    });
  }
});
"#;

/// Makes signal fields of `obj` (`Changed`, ...) lazily as they are first read.
pub fn lazy_signals(
    ctx: &mut HostCtx<'_>,
    vmx: &Rc<Vmx>,
    obj: Val,
    service: &str,
    fields: &'static [&'static str],
) -> JsResult<()> {
    let names = ctx.new_array(fields.len());
    for &f in fields {
        let s = ctx.new_str(f);
        ctx.array_push(names, s);
    }
    let v = vmx.clone();
    let svc = service.to_owned();
    let make = ctx.new_local_fn("lazy_signal", move |ctx, args| {
        let key = arg_str(ctx, args, 0).map_err(|e| e.to_val(ctx))?;
        let full = format!("{svc}.{key}");
        let s = make_signal(ctx, &v, &full).map_err(|e| e.to_val(ctx))?;
        // What it follows now is its first value: a change from here on fires it.
        cx::with_app(|app| watch::baseline(app, &v.half, &full));
        Ok(s)
    });
    opencode_plugin_runtime::chunk::eval_call(
        ctx,
        "=lazy_signals",
        LAZY_SIGNALS_JS,
        &[obj, names, make],
    )?;
    Ok(())
}


/// `ctx.CreateEditor(initial)`: the n-th editor this setup made is the window's n-th text field
/// of the plugin, its text and caret kept across reloads.
pub fn create_editor(
    ctx: &mut HostCtx<'_>,
    vmx: &Rc<Vmx>,
    initial: Option<String>,
) -> JsResult<Val> {
    let index = vmx.half.editors_made.get();
    vmx.half.editors_made.set(index + 1);
    super::editors::ensure(&vmx.half.id, index, initial.as_deref().unwrap_or_default());
    let obj = ctx.new_object(18);
    let k_id = ctx.key("id");
    ctx.obj_set(obj, k_id, Val::from(index as i64));
    let k_plugin = ctx.key("plugin");
    let plugin_val = ctx.new_str(&vmx.half.id);
    ctx.obj_set(obj, k_plugin, plugin_val);

    let id = vmx.half.id.clone();
    let p = id.clone();
    method(ctx, obj, "Text", move |ctx, _| {
        cx::read(Dep::Editor(p.clone(), index));
        let text = super::editors::text(&p, index);
        Ok(ctx.new_str(&text))
    });
    let p = id.clone();
    method(ctx, obj, "Version", move |_, _| {
        cx::read(Dep::Editor(p.clone(), index));
        Ok(Val::num(super::editors::version(&p, index) as f64))
    });
    let p = id.clone();
    method(ctx, obj, "SetText", move |ctx, args| {
        let text = arg_str(ctx, args, 0)?;
        super::editors::set_text(&p, index, &text);
        Ok(Val::UNDEFINED)
    });
    let p = id.clone();
    method(ctx, obj, "Focus", move |_, _| {
        super::editors::focus(&p, index);
        cx::ask(&p, cx::Request::Redraw);
        Ok(Val::UNDEFINED)
    });
    let p = id.clone();
    method(ctx, obj, "Blur", move |_, _| {
        super::editors::blur(&p, index);
        cx::ask(&p, cx::Request::Redraw);
        Ok(Val::UNDEFINED)
    });
    let p = id.clone();
    method(ctx, obj, "SelectAll", move |_, _| {
        super::editors::select_all(&p, index);
        cx::ask(&p, cx::Request::Redraw);
        Ok(Val::UNDEFINED)
    });
    let p = id.clone();
    method(ctx, obj, "Focused", move |_, _| {
        cx::read(Dep::Editor(p.clone(), index));
        Ok(Val::bool(super::editors::focused(&p, index)))
    });
    let p = id.clone();
    method(ctx, obj, "Selection", move |ctx, _| {
        cx::read(Dep::Editor(p.clone(), index));
        let (start, stop) = super::editors::selection(&p, index);
        Ok(record(ctx, 2, |sel| {
            sel.int("start", start as i64);
            sel.int("stop", stop as i64);
        }))
    });
    let p = id.clone();
    method(ctx, obj, "SetSelection", move |_, args| {
        let start = arg_i64(args, 0)?;
        let stop = arg_i64(args, 1)?;
        let a = usize::try_from(start.max(0)).unwrap_or(usize::MAX);
        let b = usize::try_from(stop.max(0)).unwrap_or(usize::MAX);
        if super::editors::set_selection(&p, index, a, b) {
            cx::ask(&p, cx::Request::Redraw);
        }
        Ok(Val::UNDEFINED)
    });
    let p = id.clone();
    method(ctx, obj, "Insert", move |ctx, args| {
        let text = arg_str(ctx, args, 0)?;
        if super::editors::insert(&p, index, &text) {
            cx::ask(&p, cx::Request::EditorChanged(index));
        }
        Ok(Val::UNDEFINED)
    });
    let p = id.clone();
    method(ctx, obj, "Undo", move |_, _| {
        if super::editors::undo(&p, index) {
            cx::ask(&p, cx::Request::EditorChanged(index));
        }
        Ok(Val::UNDEFINED)
    });
    let p = id;
    method(ctx, obj, "Redo", move |_, _| {
        if super::editors::redo(&p, index) {
            cx::ask(&p, cx::Request::EditorChanged(index));
        }
        Ok(Val::UNDEFINED)
    });
    for field in ["Changed", "Submitted", "FocusChanged", "KeyPressed"] {
        let sig = make_signal(ctx, vmx, &format!("editor.{index}.{field}"))?;
        let k = ctx.key(field);
        ctx.obj_set(obj, k, sig);
    }
    Ok(obj)
}

/// Alias matching `bridge::ctx`'s call site `services::editor`.
pub use create_editor as editor;

/// What `dep` reads now, as a number that changes with it.
pub fn dep_version(app: &App, dep: &Dep) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    match dep {
        Dep::Session(id) => session_version(app, id).hash(&mut h),
        Dep::Routed => app.active_session_id().hash(&mut h),
        Dep::Sessions => {
            let running = watch::running_ancestors(app);
            app.sessions
                .iter()
                .map(|s| session::session_version_for(app, s, running.contains(s.id.as_str())))
                .for_each(|v| v.hash(&mut h));
        }
        Dep::Model(provider, model) => session::model_version(app, provider, model).hash(&mut h),
        Dep::Models => session::models_version(app).hash(&mut h),
        Dep::Resource(plugin, path) => app
            .plugins
            .half(plugin)
            .and_then(|half| half.resources.borrow().get(path).map(|r| r.ticket.generation()))
            .hash(&mut h),
        Dep::Store(plugin, key) => store_version(plugin, key).hash(&mut h),
        Dep::MemoryStore(plugin, key) => store::memory_version(plugin, key).hash(&mut h),
        Dep::Editor(plugin, index) => super::editors::version_in(app, plugin, *index).hash(&mut h),
        Dep::Popover(plugin, id) => app.plugins.overlay.popover_open(plugin, id).hash(&mut h),
        Dep::Flyout(plugin) => app.plugins.overlay.flyout_row(plugin).hash(&mut h),
        Dep::Dialog(plugin, id) => app
            .plugins
            .dialog
            .as_ref()
            .is_some_and(|o| *o.plugin == **plugin && o.id == *id)
            .hash(&mut h),
        Dep::AnyDialog => ui::any_dialog_open(app).hash(&mut h),
        Dep::Panel(plugin, panel) => {
            ui::panel_state(app, plugin, panel, app.active_session_id().unwrap_or_default())
                .hash(&mut h)
        }
        Dep::SideWidth => {
            let laid_w = app.kernel.slots.get(&crate::panels::SIDE).laid_w.get();
            app.side_width(laid_w).to_bits().hash(&mut h);
        }
        Dep::StoredPanels(sid) => {
            let root = app.panel_root(sid);
            if let Some(st) = app.kernel.slots.get(&crate::panels::SIDE).sessions.get(root) {
                st.tab_state.tabs.all.hash(&mut h);
            }
        }
        Dep::LayoutScroll(plugin, key) => ui::scroll_version(app, plugin, key).hash(&mut h),
        Dep::SplitPane(key) => super::ui::split_pane::dep_version(app, key).hash(&mut h),
        Dep::Narrow => ui::narrow(app).hash(&mut h),
        Dep::Locale => opencode_i18n::locale().id().hash(&mut h),
        Dep::ReducedMotion => (*app.appearance_state.reduced_motion).hash(&mut h),
        Dep::HostWindowCount => crate::windows::host_window_count().hash(&mut h),
        Dep::Tooltip(key) => super::ui::tooltip::dep_version(app, key).hash(&mut h),
        Dep::Now => (*app.now_ms).hash(&mut h),
        Dep::Server => (app.server_key(), app.can_write()).hash(&mut h),
        Dep::Servers => servers_version(app).hash(&mut h),
        Dep::Contract(id) => store::contract_generation(id).hash(&mut h),
        Dep::Dev(name) => format!("{:?}", diag::get(app, name)).hash(&mut h),
        Dep::Console => super::console::version().hash(&mut h),
        Dep::Diff(session) => super::native::diff::version(app, session).hash(&mut h),
        Dep::DiffMode => (app.kernel.slots.get(&crate::review::REVIEW).diff_mode
            == rune_kit::diff::DiffMode::Split)
            .hash(&mut h),
        Dep::DiffTotals(session) => super::native::diff::totals_version(app, session).hash(&mut h),
        Dep::DiffTree(session) => super::native::diff::tree_version(app, session).hash(&mut h),
        Dep::DiffMeta(session) => super::native::diff::meta_version(app, session).hash(&mut h),
        Dep::NarrowReview(session) => super::native::diff::narrow_version(app, session).hash(&mut h),
        Dep::Files(session) => super::native::files::version(app, session).hash(&mut h),
        Dep::FilesMissing(session, path) => {
            super::native::files::missing_version(app, session, path).hash(&mut h)
        }
        Dep::FilesTree(session) => super::native::files::tree_version(app, session).hash(&mut h),
        Dep::FilesDoc(session, path) => {
            super::native::files::doc_version(app, session, path).hash(&mut h)
        }
        Dep::Terminals(session) => super::native::terminal::version(app, session).hash(&mut h),
        Dep::TerminalScreen(session) => {
            super::native::terminal::screen_version(app, session).hash(&mut h)
        }
        Dep::Sidebar => {
            let pane_w = super::native::sidebar::current_panel_width(app);
            let single = super::native::sidebar::PanelSidebar::is_single_pane(pane_w);
            let ps = &app.workspace_panes.panel_sidebar;
            (ps.opened, ps.narrow_pane, single, ps.width.map(f32::to_bits), ps.side).hash(&mut h);
        }
        Dep::Plugin(id) => app
            .plugins
            .list
            .iter()
            .find(|p| p.half.id == *id)
            .map(|p| p.half.surface_version(p.script()))
            .hash(&mut h),
        Dep::Updater => crate::updater::revision(app).hash(&mut h),
        Dep::Image(plugin, id) => {
            app.plugins.shared.images.borrow().dep_stamp(plugin, *id).hash(&mut h)
        }
        Dep::Video(plugin, url) => {
            app.plugins.shared.videos.borrow().inline_failed(plugin, url).hash(&mut h)
        }
        Dep::VideoHandle(plugin, id) => {
            app.plugins.shared.videos.borrow().snapshot(plugin, *id).hash(&mut h)
        }
        Dep::VideoControls(plugin, id) => {
            app.plugins.shared.videos.borrow().controls_tick(plugin, *id).hash(&mut h)
        }
        #[cfg(feature = "office")]
        Dep::Office(id) => crate::office::registry::version(*id).hash(&mut h),
        #[cfg(not(feature = "office"))]
        Dep::Office(_) => 0.hash(&mut h),
        Dep::Browser => super::native::browser::version(app).hash(&mut h),
        Dep::EmbedEngine => super::native::embeds::engine_version(app).hash(&mut h),
        Dep::Embed(plugin, id) => super::native::embeds::version(app, plugin, id).hash(&mut h),
        Dep::AuxWindow(plugin, id) => super::aux_windows::version(app, plugin, id).hash(&mut h),
        Dep::AuxWindows(plugin) => super::aux_windows::list_version(app, plugin).hash(&mut h),
        Dep::Composer => {
            use crate::pickers::PickerHost as _;
            let sel = app.selection();
            let sid = app.active_session_id();
            let revert = sid.and_then(|id| app.session(id).and_then(|i| i.revert.as_deref()));
            let steering =
                sid.is_some_and(|id| app.inbox_for(id).is_some_and(|i| i.steering().next().is_some()));
            (
                app.has_composer(),
                app.settings_open(),
                app.kernel.slots.get(&crate::add_menu::ADD_MENU).shell(),
                app.settings.follow_up as u8,
                (revert, steering),
                app.composer_directory(),
                sel.model.provider,
                sel.model.id,
                sel.model.variant,
                app.composer_ext.pickers.models.len(),
                app.composer_ext.pickers.open().map(crate::pickers::Kind::key),
                crate::quote::QuoteHost::quote_session(app).is_some(),
            )
                .hash(&mut h);
        }
        Dep::ComposerText => {
            app.composer.text.hash(&mut h);
        }
        Dep::Tabs => {
            tabs::tabs_version(app).hash(&mut h);
        }
        Dep::PeerSessions(key) => {
            session_peer::peer_sessions_version(app, key).hash(&mut h);
        }
        Dep::AllSessions => {
            session_peer::all_sessions_version(app).hash(&mut h);
        }
        Dep::TimelineTurns(sid) => {
            timeline::turns_version_for(app, sid).hash(&mut h);
        }
        Dep::TimelineActive => {
            timeline::active_message(app).hash(&mut h);
        }
        Dep::ComposerFocus => {
            let edit = &*app.composer;
            (app.has_composer(), app.settings_open(), edit.focused, edit.is_composing())
                .hash(&mut h);
        }
        Dep::Comments(sid) => {
            comments::version(app, sid).hash(&mut h);
        }
        Dep::CustomDiff(id) => {
            super::native::custom_diff::version(app, *id).hash(&mut h);
        }
    }
    h.finish()
}

/// A number that changes with the listed servers and their health.
pub fn servers_version(app: &App) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    super::server_sources::version().hash(&mut h);
    crate::servers::version().hash(&mut h);
    crate::servers::runtime::version().hash(&mut h);
    crate::servers::health::version().hash(&mut h);
    let mut health: Vec<_> = app.plugins.shared.facts.health.iter().collect();
    health.sort();
    health.hash(&mut h);
    h.finish()
}

/// Runs `f` with the active entry's `&App`, or raises the error a binding raises without one.
pub fn with_app<R>(what: &str, f: impl FnOnce(&App) -> JsResult<R>) -> JsResult<R> {
    cx::with_app(f)
        .unwrap_or_else(|| Err(JsError::runtime(format!("{what} can only be read while the plugin runs"))))
}
