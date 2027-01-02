//! PsychoScript plugins' panels in a session's side region. Each running plugin that adds panels
//! is a provider of its own (`App::all_panels`), keyed as Desktop keys a plugin's tabs: a panel
//! without `list` is one tab, `<plugin>:<panel>`; an instance panel's tabs are
//! `<plugin>:<instance>`, as its `list` names them, and share one mounted render.
//!
//! Its `session.panel` menu items are its entries in the `+` menu and the New tab view.

use opencode_plugin_runtime::contribs::Contrib;
use opencode_plugin_spec::{PanelPane, PanelSpec, PanelTab};
use opencode_ui::virtual_key::{with_prefixed_key, with_stack_key_parts};
use rune::{El, Tx, col};
use rune_psychoscript::{Data, JsFn};

use std::borrow::Cow;
use std::hash::{Hash, Hasher};

mod eval;

use self::eval::{answer_session, answer_with, find_panel_fn, is_panel_key, listed, owner, spec_id};
pub(crate) use super::panel_cache::{AnswerEntry, AnswerKey, DepDeduper, Listed, ListedKey, answer_key_session, has_side_width_dep, hash_cached_deps};
use super::surfaces::{render_lazy, stamp_surface_deps};
use crate::App;
use crate::palette::Pal;
use crate::panels::width::quantize_bucket;
use crate::panels::{ClosedPanelTab, ClosedTabInfo, PanelLauncherDesc, PanelRegistration, PanelSessionCtx, PanelTabDesc, PanelViewCtx, SessionPane, SessionTabs};
use crate::plugin_host::icons::{intern, resolve};
use crate::plugin_host::services::map;
use crate::plugin_host::bridge::command_flags;
use crate::plugin_host::{Tier, commands, cx, dormant, epoch};

/// `f(args)` of plugin `i`, the last answer while nothing it read changed.
pub(crate) fn answer(app: &App, i: usize, key: &str, f: &JsFn, args: &[Data]) -> Option<Data> {
    answer_with(app, i, key, f, || args)
}

/// A provider per running plugin with panels or `session.panel` menu items, ordered by its
/// panels' lowest `order`.
pub fn providers(app: &App) -> Vec<PanelRegistration> {
    rune::Tracked::untracked(&app.plugins)
        .listed()
        .filter_map(|(_, p)| {
            let c = p.half.contribs.borrow();
            let items = c.menu_items.iter().any(|m| m.spec.menu == opencode_plugin_spec::MenuName::SessionPanel);
            if c.panels.is_empty() && !items {
                return None;
            }
            let order = c.panels.iter().filter_map(|c| c.spec.order).min().unwrap_or(40) as i32;
            // A transient panel's tabs leave the strip once its `list` no longer names them;
            // a dormant plugin cannot answer `list`, so never mark it transient until it runs.
            let transient = p.running() && c.panels.iter().any(|c| c.spec.transient == Some(true));
            Some(PanelRegistration::new(intern(&p.manifest.id), order, pane(c.panels.first().and_then(|f| f.spec.pane)), transient))
        })
        .collect()
}

fn pane(p: Option<PanelPane>) -> SessionPane {
    if p == Some(PanelPane::Bottom) { SessionPane::Bottom } else { SessionPane::Side }
}

fn hash_json(v: &serde_json::Value, h: &mut impl Hasher) {
    match v {
        serde_json::Value::Null => 0u8.hash(h),
        serde_json::Value::Bool(b) => (1u8, b).hash(h),
        serde_json::Value::Number(n) => {
            2u8.hash(h);
            if let Some(i) = n.as_i64() {
                (0u8, i).hash(h);
            } else if let Some(u) = n.as_u64() {
                (1u8, u).hash(h);
            } else if let Some(f) = n.as_f64() {
                (2u8, if f == 0.0 { 0.0f64.to_bits() } else { f.to_bits() }).hash(h);
            }
        }
        serde_json::Value::String(s) => (3u8, s).hash(h),
        serde_json::Value::Array(items) => {
            (4u8, items.len()).hash(h);
            for item in items {
                hash_json(item, h);
            }
        }
        serde_json::Value::Object(fields) => {
            (5u8, fields.len()).hash(h);
            for (k, val) in fields {
                k.hash(h);
                hash_json(val, h);
            }
        }
    }
}

/// Whether plugin `i` offers panel `id` for `session` (`PanelSpec.enabled`): its function's
/// answer for the session ([`answer`]), else its value. Call after dropping `contribs`.
fn offered(app: &App, i: usize, id: &str, static_val: Option<bool>, f: Option<&JsFn>, session: &str) -> bool {
    let Some(f) = f else { return static_val != Some(false) };
    answer_session(app, i, "enabled", id, session, f) == Some(Data::Bool(true))
}

#[derive(Clone, Copy)]
struct TabFlags {
    transient: bool,
    first: bool,
    fallback: bool,
}

impl TabFlags {
    fn from_spec(spec: &PanelSpec) -> Self {
        Self {
            transient: spec.transient == Some(true),
            first: spec.first == Some(true),
            fallback: spec.fallback == Some(true),
        }
    }
}

fn icon_of(plugin: &str, icon: Option<&str>) -> rune::IconSource {
    resolve(plugin, icon.unwrap_or("window-analytics"))
}

fn single_tab(plugin: &str, id: &str, title: String, icon: Option<&str>, flags: TabFlags) -> PanelTabDesc {
    let mut tab = PanelTabDesc::new(id, title).icon(icon_of(plugin, icon));
    if flags.transient { tab = tab.transient(); }
    if flags.first { tab = tab.first(); }
    if flags.fallback { tab = tab.fallback(); }
    tab
}

/// The plugin's tabs for the routed session: one per single panel, and the instance panels'
/// open tabs as their `list` names them.
pub fn list(app: &App, ctx: &PanelSessionCtx) -> Vec<PanelTabDesc> {
    struct ListPanel {
        id: Cow<'static, str>,
        title: Option<String>,
        icon: Option<String>,
        flags: TabFlags,
        enabled_val: Option<bool>,
        enabled: Option<JsFn>,
        list: Option<JsFn>,
        tab_title: Option<JsFn>,
    }
    let Some((i, plug)) = rune::Tracked::untracked(&app.plugins).running().find(|(_, p)| p.manifest.id == ctx.plugin) else { return Vec::new() };
    let mut out = Vec::new();
    let mut snap = {
        let c = plug.half.contribs.borrow();
        if c.panels.is_empty() { return out; }
        let has_open_inst = || ctx.open_ids.iter().any(|id| !c.panels.iter().any(|r| r.f("list").is_none() && r.spec.id == *id));
        let has_cb = c.panels.iter().any(|q| {
            q.f("enabled").is_some()
                || (q.spec.enabled != Some(false) && if q.f("list").is_some() { has_open_inst() } else { q.f("tabTitle").is_some() })
        });
        if !has_cb {
            out.extend(
                c.panels
                    .iter()
                    .filter(|q| q.spec.enabled != Some(false) && q.f("list").is_none())
                    .map(|q| single_tab(ctx.plugin, &q.spec.id, q.spec.title.clone(), q.spec.icon.as_deref(), TabFlags::from_spec(&q.spec))),
            );
            return out;
        }
        // Snapshot only the needed fields before calling any JS callback so synchronous
        // withdraw/re-register cannot shift indices. Disabled single panels stay for `open`
        // exclusion without cloning their display strings or `PanelSpec` metadata.
        c.panels.iter().filter_map(|q| {
            let list = q.f("list").cloned();
            let enabled = q.f("enabled").cloned();
            let maybe_on = enabled.is_some() || q.spec.enabled != Some(false);
            if list.is_some() && !maybe_on { return None; }
            let is_single_on = list.is_none() && maybe_on;
            Some(ListPanel {
                id: spec_id(ctx.plugin, q),
                title: is_single_on.then(|| q.spec.title.clone()),
                icon: maybe_on.then(|| q.spec.icon.clone()).flatten(),
                flags: TabFlags::from_spec(&q.spec),
                enabled_val: q.spec.enabled,
                enabled,
                tab_title: is_single_on.then(|| q.f("tabTitle").cloned()).flatten(),
                list,
            })
        }).collect::<Vec<_>>()
    };
    for idx in 0..snap.len() {
        if !offered(app, i, &snap[idx].id, snap[idx].enabled_val, snap[idx].enabled.as_ref(), ctx.session_id) {
            continue;
        }
        if snap[idx].list.is_none() {
            let title = match snap[idx].tab_title.as_ref().and_then(|f| {
                answer_session(app, i, "title", &snap[idx].id, ctx.session_id, f)
            }) {
                Some(Data::String(t)) => t,
                _ => snap[idx].title.take().unwrap_or_default(),
            };
            let p = &snap[idx];
            out.push(single_tab(ctx.plugin, &p.id, title, p.icon.as_deref(), p.flags));
            continue;
        }
        let open: Vec<&str> = ctx.open_ids.iter().map(String::as_str).filter(|&id| !snap.iter().any(|q| q.list.is_none() && q.id == id)).collect();
        if open.is_empty() { continue; }
        let p = &snap[idx];
        let Some(list) = &p.list else { continue };
        let Some(tabs) = listed(app, plug, list, ctx.plugin, &p.id, ctx.session_id, &open) else { continue };
        let group = match &p.id {
            Cow::Borrowed(s) => *s,
            Cow::Owned(s) => intern(s),
        };
        out.extend(tabs.iter().filter(|t| open.contains(&t.instance.as_str())).map(|t| instance_tab(ctx.plugin, p.icon.as_deref(), group, t)));
    }
    out
}

fn instance_tab(plugin: &str, icon: Option<&str>, group: &'static str, t: &PanelTab) -> PanelTabDesc {
    let icon = match (&t.icon, &t.file) {
        (Some(name), _) => resolve(plugin, name),
        (None, Some(file)) => rune_theme_opencode::file_icons::file(opencode_kit::path::basename(file)).into(),
        (None, None) => icon_of(plugin, icon),
    };
    let mut tab = PanelTabDesc::new(t.instance.clone(), t.title.clone()).icon(icon).group(group).missing(t.missing == Some(true));
    if let Some(file) = &t.file {
        tab = tab.file(file.clone());
    }
    if t.pinned == Some(true) {
        tab = tab.pinned();
    }
    if t.transient == Some(true) {
        tab = tab.transient();
    }
    if t.draggable == Some(false) {
        tab = tab.undraggable();
    }
    if t.fallback == Some(true) {
        tab = tab.fallback();
    }
    if t.hidden == Some(true) {
        tab = tab.hidden();
    }
    tab
}

/// What a panel's functions receive about tab `tab` of `session`.
fn props(app: &App, is_instance: bool, session: &str, tab: &str, active: bool, placement: &str, size: (f32, f32)) -> Data {
    let directory = app.session_untracked(session).map_or("", |s| s.directory.as_str()).to_owned();
    let instance = if is_instance { Data::String(tab.to_owned()) } else { Data::Nil };
    map([
        ("sessionId", Data::String(session.to_owned())),
        ("directory", Data::String(directory)),
        ("instance", instance),
        ("active", Data::Bool(active)),
        ("placement", Data::String(placement.into())),
        ("width", Data::Integer(size.0.round() as i64)),
        ("height", Data::Integer(size.1.round() as i64)),
    ])
}

const MAX_DRAG_SIZES: usize = 128;

fn is_sidebar_dragging(app: &App) -> bool {
    let dragging = matches!(rune::Tracked::untracked(&app.gestures.sidebar_drag), crate::view::sidebar::Resize::Dragging(_));
    if dragging { let _ = &*app.gestures.sidebar_drag; }
    dragging
}

fn store_drag_size(cache: &std::cell::RefCell<std::collections::HashMap<String, (i64, i64)>>, key: &str, value: (i64, i64)) {
    let mut map = cache.borrow_mut();
    if map.len() >= MAX_DRAG_SIZES && !map.contains_key(key) { map.clear(); }
    map.insert(key.to_owned(), value);
}

fn resolve_drag_axis(prev: Option<i64>, exact: i64, resizing: bool, bucket_step: bool) -> i64 {
    if !resizing { return exact; }
    if !bucket_step { return prev.unwrap_or(exact); }
    let bucket = quantize_bucket(exact as f32);
    prev.filter(|&p| quantize_bucket(p as f32) == bucket).unwrap_or(bucket as i64)
}

fn resolve_drag_size(cache: &std::cell::RefCell<std::collections::HashMap<String, (i64, i64)>>, surface: &str, exact: (i64, i64), resizing: (bool, bool), compact: bool, bucket_step: bool) -> (i64, i64) {
    let prev = cache.borrow().get(surface).copied();
    if compact {
        if prev.is_some() { cache.borrow_mut().remove(surface); }
        return exact;
    }
    let resolved = (resolve_drag_axis(prev.map(|(w, _)| w), exact.0, resizing.0, bucket_step), resolve_drag_axis(prev.map(|(_, h)| h), exact.1, resizing.1, bucket_step));
    if prev != Some(resolved) { store_drag_size(cache, surface, resolved); }
    resolved
}

/// Skip 32 pt drag commits for built-in browser panes unless device emulation, an editor, or home is active.
#[cfg(not(target_arch = "wasm32"))]
fn browser_drag_exempt(app: &App, plugin: &str, tab_id: &str) -> bool {
    let b = crate::surfaces::browser::PLUGIN;
    plugin == b && rune::Tracked::untracked(&app.plugins).is_builtin_plugin(b) && !super::editors::plugin_focused(app, b)
        && tab_id.parse::<u64>().is_ok_and(|id| rune::Tracked::untracked(&app.workspace_panes.browser).host.tab(id).is_some_and(|t| t.device.is_none() && !t.url.is_empty() && t.url != "about:blank"))
}
#[cfg(target_arch = "wasm32")]
fn browser_drag_exempt(_: &App, _: &str, _: &str) -> bool { false }

/// Skip 32 pt drag commits for built-in terminal panes so drags hold the drag-start grid size and
/// emit a single `ensure_fit` PTY resize on `Phase::Up`.
fn terminal_drag_exempt(app: &App, plugin: &str) -> bool {
    let t = crate::surfaces::terminal::PLUGIN;
    plugin == t && rune::Tracked::untracked(&app.plugins).is_builtin_plugin(t)
}
/// Skip 32 pt drag commits for the built-in context panel so drags hold breakpoints while its fluid flex mosaic scales; thresholds settle on `Phase::Up`.
fn context_drag_exempt(app: &App, plugin: &str) -> bool { plugin == "context" && rune::Tracked::untracked(&app.plugins).is_builtin_plugin(plugin) }

/// Only the displayed tab consumes dimensions. Use the same resolved fallback as
/// pane_box, without re-entering plugin list callbacks from a pointer move.
pub(crate) fn needs_drag_bucket_commits(app: &App, pane: SessionPane) -> bool {
    if pane != SessionPane::Bottom && has_side_width_dep(app) { return true; }
    let Some(sid) = app.panel_session_id() else { return false };
    let side = app.kernel.slots.untracked(&crate::panels::SIDE);
    let session = side.sessions.get(sid);
    if let Some(reg) = crate::panels::peek_resolved_side_region(side).filter(|reg| reg.session_id == sid) {
        let tabs = if let Some(st) = session { &st.tab_state.tabs } else { SessionTabs::empty() };
        let active = reg.pane_active(pane, tabs);
        if let Some(entry) = active.as_deref().and_then(|key| reg.entry(key)) {
            return if entry.plugin == "file" { !rune::Tracked::untracked(&app.plugins).is_builtin_plugin("file") } else { !browser_drag_exempt(app, entry.plugin, &entry.tab.id) && !terminal_drag_exempt(app, entry.plugin) && !context_drag_exempt(app, entry.plugin) };
        }
    }
    session.is_some_and(|st| crate::panels::tabs::session_pane_tab(&st.tab_state.tabs, pane).is_some()
        || st.tab_state.tabs.all.iter().any(|k| crate::panels::tabs::session_tab_pane(&st.tab_state.tabs, k) == pane))
}

/// `app.side_width(laid_w)` quantized to 32 pt while a horizontal divider drag is
/// active (holding the starting idle width within its initial 32 px bucket and bypassing/clearing
/// while compact so compact-to-full promotion emits the promoted width), snapping exact on `Phase::Up`.
pub(crate) fn side_width_for_plugin(app: &App) -> f32 {
    let side = app.kernel.slots.get(&crate::panels::SIDE);
    let exact = app.side_width(side.laid_w.get());
    let plugins = rune::Tracked::untracked(&app.plugins);
    let compact = crate::panels::width::side_bar_hidden(app);
    let resizing = side.chat_resize.dragging() || is_sidebar_dragging(app);
    crate::panels::width::quantize_drag_w(&plugins.drag_side_width, exact, resizing, compact, true)
}

/// Keep the release subscription only while resizing.
fn active_resize_axes(app: &App, pane: SessionPane, mobile: bool) -> (bool, bool) {
    if mobile {
        return (false, false);
    }
    let side = app.kernel.slots.untracked(&crate::panels::SIDE);
    let sidebar_dragging = is_sidebar_dragging(app);
    match pane {
        SessionPane::Side | SessionPane::Split => (
            side.chat_resize.dragging() || sidebar_dragging,
            side.split_resize.dragging() || side.bottom_resize.dragging(),
        ),
        SessionPane::Bottom => (sidebar_dragging, side.bottom_resize.dragging()),
    }
}

/// plugins/file/panel.js only consumes width for the native single-pane switch and
/// a visible tree's 60% cap. The default 240 pt tree never hits it in two-pane mode.
fn files_drag_width(app: &App, ctx: &PanelViewCtx, surface: &str) -> f32 {
    use crate::plugin_host::native::sidebar::{DEFAULT_W, PanelSidebar, SINGLE_PANE_W};
    let tree = &app.workspace_panes.panel_sidebar;
    let tree_w = if tree.files_tree_shown || !ctx.tab.id.starts_with("//") {
        tree.width.unwrap_or(DEFAULT_W)
    } else {
        0.0
    };
    #[derive(PartialEq)]
    enum FilesWidth { Single, Split, Capped(f32) }
    let mode = move |w: f32| {
        if PanelSidebar::is_single_pane(w) { FilesWidth::Single }
        else if w * 0.6 < tree_w { FilesWidth::Capped(quantize_bucket(w).max(SINGLE_PANE_W)) }
        else { FilesWidth::Split }
    };
    // Read the live pane so a sibling's bucket cannot delay the 420 pt switch.
    let _ = opencode_ui::virtual_key::with_prefixed_key("pane-", ctx.pane.name(), move |k| rune::memo::layout_with(k, move |r| mode(r[2])));
    let side = app.kernel.slots.untracked(&crate::panels::SIDE);
    let w = match ctx.pane {
        SessionPane::Bottom => side.laid_w.get() - app.sidebar_shown_w() - 16.0,
        _ => side.live_size.side_w.get(),
    };
    // Use the bucket floor even on entry so shrinking within it never exceeds
    // the cap. The first split bucket starts at 420, not its nominal 416.
    let current = mode(w);
    if let FilesWidth::Capped(floor) = current { return floor; }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let held = plugins.panel_drag_sizes.borrow().get(surface).map_or(ctx.pane_size.0, |&(w, _)| w as f32);
    if mode(held) == current { held } else { w }
}

/// A tab's content.
pub fn render(app: &App, p: &Pal, ctx: &PanelViewCtx) -> El {
    let Some((i, spec_id, is_instance, f)) = find_panel_fn(app, ctx.plugin, &ctx.tab.id, "render") else {
        return rune::el();
    };
    let plugins = rune::Tracked::untracked(&app.plugins);
    let placement = if ctx.mobile { "mobile" } else { "side" };
    struct RestoreScale<'a>(&'a crate::plugin_host::PanelScale, f32);
    impl Drop for RestoreScale<'_> { fn drop(&mut self) { self.0.replace(self.1); } }
    struct RestoreWidth<'a>(&'a std::cell::Cell<f32>, f32);
    impl Drop for RestoreWidth<'_> { fn drop(&mut self) { self.0.set(self.1); } }
    let instance_opt = is_instance.then_some(ctx.tab.id.as_str());
    let instance = instance_opt.unwrap_or("");
    let suffix = if ctx.mobile { ":mobile" } else { "" };
    // Built-in Files tabs share one sidebar tree/filter across `file:open` and `file://<path>`;
    // keying the surface by pane and the wrapper without `instance` keeps the sidebar mounted
    // (preserving its scroll position) while keeping split panes independent.
    let shared_file = is_instance && !ctx.mobile && ctx.plugin == "file" && plugins.is_builtin_plugin(ctx.plugin);
    let surface_parts: [&str; 7] = if shared_file {
        ["panel:", &spec_id, ":", ctx.session_id, ":", ctx.pane.name(), ""]
    } else {
        ["panel:", &spec_id, ":", ctx.session_id, ":", instance, suffix]
    };
    let compact = if !ctx.mobile {
        let root = app.panel_root(ctx.session_id);
        let _paused = rune::tracked::Paused::new();
        crate::panels::width::active_compact_in_pane(app, ctx.pane)
            .is_some_and(|(sid, key)| sid == root && is_panel_key(&key, ctx.plugin, &ctx.tab.id))
    } else {
        false
    };
    let (resize_w, resize_h) = active_resize_axes(app, ctx.pane, ctx.mobile);
    let file_drag = shared_file && resize_w && !compact;
    let hold_drag = !compact && (resize_w || resize_h) && (browser_drag_exempt(app, ctx.plugin, &ctx.tab.id) || terminal_drag_exempt(app, ctx.plugin) || context_drag_exempt(app, ctx.plugin));
    with_stack_key_parts(&surface_parts, |surface| {
        let width = if file_drag { files_drag_width(app, ctx, surface) } else { ctx.pane_size.0 };
        let exact = (width.round() as i64, ctx.pane_size.1.round() as i64);
        let (w_px, h_px) = resolve_drag_size(&plugins.panel_drag_sizes, surface, exact, (resize_w && !file_drag, resize_h), compact, !hold_drag);
        let active_panel_w = if !compact && resize_w && !file_drag { w_px as f32 } else { width };
        let _restore_scale = RestoreScale(&plugins.panel_scale, plugins.panel_scale.replace(ctx.env_scale));
        let _restore_width = RestoreWidth(&plugins.panel_width, plugins.panel_width.replace(active_panel_w));
        let directory = app.session_untracked(ctx.session_id).map_or("", |s| s.directory.as_str());
        // The nested view it opened in the More drawer (`Layout:OpenDrawerView`).
        let more = &app.layout.narrow.more;
        let nested_data = ctx
            .mobile
            .then(|| more.nested())
            .flatten()
            .filter(|_| more.drawn_view().is_some_and(|v| is_panel_key(v, ctx.plugin, &spec_id)))
            .map(|n| &n.data);
        let mut ph = std::hash::DefaultHasher::new();
        (ctx.session_id, directory, instance_opt, ctx.visible, placement, w_px, h_px).hash(&mut ph);
        if !ctx.mobile {
            (ctx.pane.name(), compact).hash(&mut ph);
        }
        nested_data.is_some().hash(&mut ph);
        // A browser page keeps its last frame against the side card's trailing edge while the
        // card is uncovered from its leading one.
        app.kernel.slots.untracked(&crate::panels::SIDE).reveals_from_end().hash(&mut ph);
        if let Some(nd) = nested_data {
            hash_json(nd, &mut ph);
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _panel_slot = crate::surfaces::browser::view::begin_panel_render(crate::surfaces::browser::pane_target(ctx.pane), ctx.mobile);
        #[cfg(not(target_arch = "wasm32"))]
        let track_surface = (ctx.visible && !ctx.mobile)
            .then(|| (plugins.renders.get(), crate::surfaces::browser::poll::begin_panel_surface_render()));
        let body = render_lazy(app, p, i, surface, &f, ph.finish(), || {
            let inst_val = if is_instance { Data::String(ctx.tab.id.clone()) } else { Data::Nil };
            let mut data = map([
                ("sessionId", Data::String(ctx.session_id.to_owned())),
                ("directory", Data::String(directory.to_owned())),
                ("instance", inst_val),
                ("active", Data::Bool(ctx.visible)),
                ("placement", Data::String(placement.into())),
                ("width", Data::Integer(w_px)),
                ("height", Data::Integer(h_px)),
            ]);
            if !ctx.mobile && let Data::Map(fields) = &mut data {
                fields.insert("pane".to_owned(), Data::String(ctx.pane.name().to_owned()));
                fields.insert("compact".to_owned(), Data::Bool(compact));
            }
            if let (Some(nd), Data::Map(fields)) = (nested_data, &mut data) {
                fields.insert("drawer".to_owned(), crate::plugin_host::services::json_to_data(nd));
            }
            data
        });
        #[cfg(not(target_arch = "wasm32"))]
        if let Some((renders_before, guard)) = track_surface {
            if plugins.renders.get() != renders_before {
                guard.finish(
                    app,
                    app.panel_root(ctx.session_id).to_owned(),
                    crate::panels::panel_key(ctx.plugin, &ctx.tab.id),
                    true,
                );
            } else {
                drop(guard);
            }
        }
        let body = if ctx.plugin == "btw" && instance.starts_with("ses_") && plugins.is_builtin_plugin("btw") {
            crate::plugin_host::native::thread::view(app, p, ctx.session_id, instance, width, body)
        } else {
            body
        };
        let key_parts: [&str; 6] = if instance.is_empty() || shared_file {
            ["plugin-", ctx.plugin, "-", &spec_id, "", ""]
        } else {
            ["plugin-", ctx.plugin, "-", &spec_id, "-", instance]
        };
        #[cfg(not(target_arch = "wasm32"))]
        let review_bar = if ctx.plugin == crate::surfaces::browser::PLUGIN
            && plugins.is_builtin_plugin(ctx.plugin)
            && ctx.visible
        {
            instance
                .parse::<u64>()
                .ok()
                .and_then(|tab_id| crate::browser::prompts::app_link_review_bar(app, p, tab_id))
        } else {
            None
        };
        #[cfg(target_arch = "wasm32")]
        let review_bar: Option<El> = None;
        // Keep layout/clip modifiers off `body`'s `memo_with_hash` placeholder so Rune's
        // `same_root_el` flattened-node reuse succeeds on hits. The `"panel-body"` `col()` wrapper
        // grows and clips (a panel root without `h: "full"` or `grow: 1` sizes to content, matching
        // `surfaces::file_viewer`), and its static key keeps `same_path` stable across `review_bar`
        // toggles.
        let panel_body = col().key("panel-body").w_full().grow(1.0).min_h(0.0).clip_soft(0.0).child(body);
        let panel_body = if ctx.plugin == super::panel_scroll::PLUGIN_ID
            && ctx.tab.id == super::panel_scroll::PANEL_ID
            && plugins.is_builtin_plugin(ctx.plugin)
        {
            super::panel_scroll::on_panel_body_mount(panel_body, ctx.mobile)
        } else {
            panel_body
        };
        with_stack_key_parts(&key_parts, |k| col().key(k))
            .w_full()
            .h_full()
            .children(review_bar)
            .child(panel_body)
    })
}

/// A tab's own label in the strip (`PanelSpec.label`).
pub fn tab_lead(app: &App, p: &Pal, plugin: &str, tab: &PanelTabDesc, selected: bool) -> Option<El> {
    let (i, spec_id, is_instance, label) = find_panel_fn(app, plugin, &tab.id, "label")?;
    let session = app.active_session_id().unwrap_or_default();
    let mut ph = std::hash::DefaultHasher::new();
    (session, is_instance.then_some(tab.id.as_str()), selected, false).hash(&mut ph);
    Some(with_stack_key_parts(&["label:", &spec_id, ":", session, ":", &tab.id], |surface| {
        render_lazy(app, p, i, surface, &label, ph.finish(), || {
            let instance = if is_instance { Data::String(tab.id.clone()) } else { Data::Nil };
            map([("sessionId", Data::String(session.to_owned())), ("instance", instance), ("active", Data::Bool(selected)), ("preview", Data::Bool(false))])
        })
    }))
}

/// Version stamp of `tab`'s custom strip label (`None` when the tab draws the standard icon + title).
pub fn tab_lead_stamp(app: &App, p: &Pal, plugin: &str, tab: &PanelTabDesc, selected: bool) -> Option<u64> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let (_, plug) = plugins.running().find(|(_, p)| p.manifest.id == plugin)?;
    let session = app.active_session_id().unwrap_or_default();
    let panel_id = {
        let c = plug.half.contribs.borrow();
        let q = &c.panels[owner(&c.panels, &tab.id)?];
        q.f("label")?;
        spec_id(plugin, q)
    };
    let script = plug.script()?;
    let dep_stamp = with_stack_key_parts(&["label:", &panel_id, ":", session, ":", &tab.id], |surface| {
        plug.half.reads.borrow().get(surface).map(|reads| stamp_surface_deps(app, plugins, reads))
    });
    // Until the label has rendered once and recorded its reads, force a build.
    let Some(dep_stamp) = dep_stamp else {
        return Some(plugins.renders.get().wrapping_add(1) | (1u64 << 63));
    };
    let mut h = std::hash::DefaultHasher::new();
    (plug.half.surface_version(Some(script)), epoch(), p.theme, p.generation, p.dark, dep_stamp, session, &tab.id, selected).hash(&mut h);
    Some(h.finish())
}

/// The plugin's `+` and New tab entries: each single panel that wants a launcher, then its
/// `session.panel` menu items (`menu:<key>`).
pub fn launchers(app: &App, ctx: &PanelSessionCtx) -> Vec<PanelLauncherDesc> {
    let Some((i, plug)) = rune::Tracked::untracked(&app.plugins).running().find(|(_, p)| p.manifest.id == ctx.plugin) else { return asleep_launchers(app, ctx) };
    let is_launcher = |q: &Contrib<PanelSpec>| q.f("list").is_none() && q.spec.launcher != Some(false);
    let make = |spec: &PanelSpec| PanelLauncherDesc::new(intern(&spec.id), spec.title.clone(), icon_of(ctx.plugin, spec.icon.as_deref()), spec.order.unwrap_or(0) as i32)
        .description(spec.description.clone().or_else(|| plug.manifest.description.clone()))
        .opened(ctx.open_ids.contains(&spec.id));
    let mut out = Vec::new();
    let snap = {
        let c = plug.half.contribs.borrow();
        if c.panels.iter().any(|q| is_launcher(q) && q.f("enabled").is_some()) {
            c.panels.iter().filter(|q| is_launcher(q)).map(|q| (q.spec.clone(), q.f("enabled").cloned())).collect::<Vec<_>>()
        } else {
            out.extend(c.panels.iter().filter(|q| is_launcher(q) && q.spec.enabled != Some(false)).map(|q| make(&q.spec)));
            Vec::new()
        }
    };
    for (spec, enabled) in snap {
        if offered(app, i, &spec.id, spec.enabled, enabled.as_ref(), ctx.session_id) { out.push(make(&spec)); }
    }
    out.extend(commands::panel_menu_items(app, i, ctx.session_id));
    out
}

/// [`launchers`] of a dormant plugin, from its record: single panels and `session.panel` items
/// without dynamic `enabled`/`when`, plus natively evaluated bundled ones; others wait to start.
fn asleep_launchers(app: &App, ctx: &PanelSessionCtx) -> Vec<PanelLauncherDesc> {
    let Some((i, p)) = rune::Tracked::untracked(&app.plugins).listed().find(|(_, p)| p.manifest.id == ctx.plugin && !p.running()) else { return Vec::new() };
    let (id, bundled) = (p.manifest.id.as_str(), p.tier == Tier::Bundled);
    let fns = |key: &str, name: &str| dormant::recorded_fn(app, id, "panels", key, name);
    let c = p.half.contribs.borrow();
    let need_panel = c.panels.iter().any(|q| !fns(q.key, "list") && q.spec.launcher != Some(false) && fns(q.key, "enabled") && !(bundled && command_flags::handles_panel(id, q.key)));
    let need_menu = c.menu_items.iter().any(|m| m.spec.menu == opencode_plugin_spec::MenuName::SessionPanel && dormant::recorded_fn(app, id, "menu_items", m.key, "when") && !(bundled && command_flags::handles_panel_menu(id, m.key, "when")));
    if dormant::launchers_visible(app, ctx.session_id) && (need_panel || need_menu) {
        dormant::want_now(app, id);
    }
    let mut out: Vec<PanelLauncherDesc> = c
        .panels
        .iter()
        .filter(|q| !fns(q.key, "list") && q.spec.launcher != Some(false) && if fns(q.key, "enabled") { bundled && command_flags::evaluate_panel(app, id, q.key) == Some(true) } else { q.spec.enabled != Some(false) })
        .map(|q| {
            let description = q.spec.description.clone().or_else(|| p.manifest.description.clone());
            PanelLauncherDesc::new(intern(&q.spec.id), q.spec.title.clone(), icon_of(id, q.spec.icon.as_deref()), q.spec.order.unwrap_or(0) as i32).description(description).opened(ctx.open_ids.contains(&q.spec.id))
        })
        .collect();
    drop(c);
    out.extend(commands::panel_menu_items(app, i, ctx.session_id));
    out
}

/// Opens entry `id` of plugin `plugin`: runs its `session.panel` item `id` (whose row keys as
/// Desktop's launcher does, `side-launch-<plugin>-<id>`), else opens panel `id`'s tab in `pane`.
pub fn open_entry(app: &mut App, plugin: &str, id: &str, pane: SessionPane, tx: &mut Tx) {
    let session = app.active_session_id().unwrap_or_default().to_owned();
    if !commands::run_menu_item(app, &format!("{plugin}.{id}"), &session, tx) {
        let _ = crate::plugin_host::ensure_plugin_running(app, plugin);
        app.open_side_tab(&crate::panels::panel_key(plugin, id), Some(pane), false, false, tx);
    }
}

/// The pointer came onto entry `id` of plugin `plugin`: its `session.panel` item's `hover` runs
/// with the session.
pub fn hover_entry(app: &mut App, plugin: &str, id: &str, tx: &mut Tx) {
    let session = app.active_session_id().unwrap_or_default().to_owned();
    commands::hover_menu_item(app, &format!("{plugin}.{id}"), &session, tx);
}

/// Tab `tab` of `session` became selected, or the side region opened onto it: its panel's
/// `onFocus` runs at the next poll.
pub fn focused(app: &mut App, plugin: &str, session: &str, tab: &str, restored: bool) {
    let Some((i, _, is_instance, f)) = find_panel_fn(app, plugin, tab, "onFocus") else { return };
    let mut data = props(app, is_instance, session, tab, true, "side", (0.0, 0.0));
    if let Data::Map(m) = &mut data {
        m.insert("restored".into(), Data::Bool(restored || app.kernel.slots.get(&crate::panels::SIDE).background_open.is_active()));
    }
    if let (Some(e), Some(script)) = (crate::plugin_host::runtime::engine::ready(app), app.plugins.list[i].adopted_script()) {
        cx::enter(app, || (e.spawn_fn)(script, &f, &[data], None));
    }
    app.plugins.asked.set(true);
}

/// Tab `tab` left `session`'s strip: its panel's `onClose` runs.
pub fn closed(app: &mut App, plugin: &str, session: &str, tab: &str, tx: &mut Tx) {
    if plugin == "btw" { crate::plugin_host::native::thread::close(app, tab, tx); }
    #[cfg(not(target_arch = "wasm32"))]
    if plugin == crate::surfaces::browser::PLUGIN
        && let Ok(id) = tab.parse::<u64>()
    {
        app.workspace_panes.browser.closing_tabs.insert(id);
    }
    if plugin == super::panel_scroll::PLUGIN_ID
        && tab == super::panel_scroll::PANEL_ID
        && rune::Tracked::untracked(&app.plugins).is_builtin_plugin(plugin)
    {
        super::panel_scroll::forget_media_scroll(app);
    }
    let Some((i, _, is_instance, f)) = find_panel_fn(app, plugin, tab, "onClose") else { return };
    let data = props(app, is_instance, session, tab, false, "side", (0.0, 0.0));
    commands::spawn(app, i, &f, &[data], tx);
}

/// What Recently closed keeps of `tab`: what its panel's `closedTab` answers (nothing for nil),
/// else its panel's `closed`, else the tab's own title.
pub fn closed_info(app: &App, plugin: &str, session: &str, tab: &PanelTabDesc) -> ClosedTabInfo {
    let found = rune::Tracked::untracked(&app.plugins).running().find(|(_, p)| p.manifest.id == plugin).and_then(|(i, p)| {
        let c = p.half.contribs.borrow();
        let q = &c.panels[owner(&c.panels, &tab.id)?];
        let f = q.f("closedTab").cloned();
        let spec = f.is_none().then(|| q.spec.closed.clone()).flatten();
        Some((i, q.f("list").is_some(), f, spec))
    });
    let Some((i, is_instance, closed_tab, spec_closed)) = found else { return ClosedTabInfo::Default };
    let closed = match closed_tab {
        Some(f) => {
            let props = props(app, is_instance, session, &tab.id, false, "side", (0.0, 0.0));
            let answer = crate::plugin_host::runtime::engine::ready(app).and_then(|e| rune::Tracked::untracked(&app.plugins).list[i].adopted_script().and_then(|s| cx::enter(app, || (e.eval_fn)(s, &f, &[props]))));
            match answer.and_then(|d| opencode_plugin_runtime::js::decode_data::<opencode_plugin_spec::ClosedTab>(&d).ok()) {
                Some(c) => c,
                None => return ClosedTabInfo::Deny,
            }
        }
        None => match spec_closed { Some(c) => c, None => return ClosedTabInfo::Default },
    };
    let icon_name = closed.icon.map(|name| {
        if !name.contains(':') && crate::plugin_host::icons::has_icon(plugin, &name) {
            format!("{plugin}:{name}")
        } else {
            name
        }
    });
    ClosedTabInfo::Allow(ClosedPanelTab { title: closed.title, icon_name, detail: closed.detail, data: closed.data })
}

/// Brings `tab` of `session` back from Recently closed with its panel's `restore`; false when
/// the panel has none, so its key opens again.
pub fn restore(app: &mut App, plugin: &str, session: &str, tab: &str, data: Option<&str>, tx: &mut Tx) -> bool {
    let _ = crate::plugin_host::ensure_plugin_running(app, plugin);
    let Some((i, _, is_instance, f)) = find_panel_fn(app, plugin, tab, "restore") else { return false };
    let props = props(app, is_instance, session, tab, false, "side", (0.0, 0.0));
    let data_arg = data.map_or(Data::Nil, |d| Data::String(d.to_owned()));
    commands::spawn(app, i, &f, &[props, data_arg], tx);
    true
}

/// Whether one of the plugin's panels asks for the wider session minimum now.
pub fn wide(app: &App, plugin: &str) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let Some((i, p)) = plugins.running().find(|(_, p)| p.manifest.id == plugin) else { return false };
    let mut first = None;
    let mut rest = Vec::new();
    for c in &p.half.contribs.borrow().panels {
        if let Some(f) = c.f("isWide") {
            let item = (spec_id(plugin, c), f.clone());
            if first.is_none() { first = Some(item); } else { rest.push(item); }
        } else if c.spec.wide == Some(true) {
            return true;
        }
    }
    first.into_iter().chain(rest).any(|(id, f)| {
        with_prefixed_key("wide:", &id, |k| answer(app, i, k, &f, &[])) == Some(Data::Bool(true))
    })
}

/// The pane the plugin's first panel names for a new tab; `dock` asks Settings › Terminal.
pub fn home_pane(app: &App, plugin: &str) -> Option<SessionPane> {
    let p = rune::Tracked::untracked(&app.plugins).running().find(|(_, p)| p.manifest.id == plugin)?.1.half.contribs.borrow().panels.first()?.spec.pane;
    Some(match p {
        Some(PanelPane::Dock) => match app.dock_placement() {
            crate::panels::DockPlacement::Side => SessionPane::Side,
            crate::panels::DockPlacement::Bottom => SessionPane::Bottom,
        },
        other => pane(other),
    })
}

pub use crate::plugin_host::runtime::boot::{has_more_mobile_views, wake_narrow_tab_panels};

/// Wakes queued or dormant plugins declaring a mobile (`PanelSpec.mobile`) view when the More
/// drawer opens (never adopting non-mobile panel plugins such as `btw`, `debug`, or `sources`).
pub fn wake_mobile_panels(app: &mut App) -> bool {
    crate::plugin_host::runtime::boot::doze_owed(app);
    let adopted = crate::plugin_host::runtime::boot::adopt_later_mobile_panels(app);
    let woke = crate::plugin_host::dormant::wake_owners(app, |c| c.panels.iter().any(|p| p.spec.mobile.is_some()));
    adopted || woke
}

/// The narrow-window views the plugins' panels offer the routed session (`PanelSpec.mobile`),
/// each keyed by its panel's tab key, `<plugin>:<panel>`.
pub fn narrow_views(app: &App) -> Vec<(String, opencode_plugin_spec::PanelMobileView)> {
    let (session, more_open) = (app.active_session_id().unwrap_or_default(), app.layout.narrow.more.is_open());
    fn owner(k: &str) -> Option<&str> { crate::panels::tabs::split_panel_key(k).map(|(id, _)| id) }
    let (active, drawn) = (owner(app.narrow_view()), app.layout.narrow.more.drawn_view().and_then(owner));
    let plugins = rune::Tracked::untracked(&app.plugins);
    for (_, p) in plugins.listed().filter(|(_, p)| !p.running()) {
        let pid = p.manifest.id.as_str();
        let shown = active == Some(pid) || drawn == Some(pid) || p.half.contribs.borrow().panels.iter().any(|c| {
            c.spec.mobile.as_ref().is_some_and(|m| more_open || m.kind == opencode_plugin_spec::PanelMobileKind::Tab)
        });
        if shown { crate::plugin_host::dormant::want_now(app, pid); }
    }
    let mut out = Vec::new();
    for (i, p) in plugins.running() {
        let pid = p.manifest.id.as_str();
        let snap = {
            let c = p.half.contribs.borrow();
            if c.panels.is_empty() { continue; }
            if !c.panels.iter().any(|q| q.spec.mobile.is_some() && q.f("enabled").is_some()) {
                for q in &c.panels {
                    if q.spec.enabled != Some(false) && let Some(m) = &q.spec.mobile {
                        out.push((crate::panels::panel_key(pid, &q.spec.id), m.clone()));
                    }
                }
                continue;
            }
            // Snapshot matching mobile panels before calling `enabled`; each VM can only mutate its own `contribs`.
            c.panels.iter().filter_map(|q| { let m = q.spec.mobile.clone()?; Some((spec_id(pid, q), q.spec.enabled, q.f("enabled").cloned(), m)) }).collect::<Vec<_>>()
        };
        for (id, enabled_val, enabled_fn, mobile) in snap {
            if offered(app, i, &id, enabled_val, enabled_fn.as_ref(), session) { out.push((crate::panels::panel_key(pid, &id), mobile)); }
        }
    }
    out
}

/// The tab key of plugin `plugin`'s panel `panel`, or of its instance `instance`.
pub fn tab_key(plugin: &str, panel: &str, instance: Option<&str>) -> String {
    crate::panels::panel_key(plugin, instance.filter(|id| !id.is_empty()).unwrap_or(panel))
}
