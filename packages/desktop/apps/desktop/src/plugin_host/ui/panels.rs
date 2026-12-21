//! PsychoScript plugins' panels in a session's side region. Each running plugin that adds panels
//! is a provider of its own (`App::all_panels`), keyed as Desktop keys a plugin's tabs: a panel
//! without `list` is one tab, `<plugin>:<panel>`; an instance panel's tabs are
//! `<plugin>:<instance>`, as its `list` names them, and share one mounted render.
//!
//! Its `session.panel` menu items are its entries in the `+` menu and the New tab view.

use opencode_plugin_runtime::contribs::Contrib;
use opencode_plugin_spec::{PanelPane, PanelSpec, PanelTab};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Tx};
use rune_psychoscript::{Data, JsFn};

use std::borrow::Cow;

mod eval;

use self::eval::{answer_session, find_panel_fn, listed, owner, spec_id};
pub(in crate::plugin_host) use self::eval::{answer_impl, render_impl, tab_lead_impl, tab_lead_stamp_impl};
pub(crate) use super::panel_cache::{AnswerEntry, AnswerKey, DepDeduper, Listed, ListedKey, answer_key_session, has_side_width_dep, hash_cached_deps};
use crate::App;
use crate::palette::Pal;
use crate::panels::{ClosedPanelTab, ClosedTabInfo, PanelLauncherDesc, PanelRegistration, PanelSessionCtx, PanelTabDesc, PanelViewCtx, SessionPane, SessionTabs};
use crate::plugin_host::bridge::command_flags;
use crate::plugin_host::icons::{intern, resolve};
use crate::plugin_host::runtime::engine;
use crate::plugin_host::services::map;
use crate::plugin_host::{Tier, commands, cx, dormant};

/// `f(args)` of plugin `i`, the last answer while nothing it read changed.
pub(crate) fn answer(app: &App, i: usize, key: &str, f: &JsFn, args: &[Data]) -> Option<Data> {
    engine::ready(app).and_then(|e| (e.panel_answer)(app, i, key, f, args))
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
    match p {
        Some(PanelPane::Bottom) => SessionPane::Bottom,
        _ => SessionPane::Side,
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
    engine::ready(app).map_or_else(Vec::new, |e| (e.panel_list)(app, ctx))
}

pub(in crate::plugin_host) fn list_impl(app: &App, ctx: &PanelSessionCtx<'_>) -> Vec<PanelTabDesc> {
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

pub(super) fn is_sidebar_dragging(app: &App) -> bool {
    let dragging = matches!(rune::Tracked::untracked(&app.gestures.sidebar_drag), crate::view::sidebar::Resize::Dragging(_));
    if dragging { let _ = &*app.gestures.sidebar_drag; }
    dragging
}

/// Skip 32 pt drag commits for built-in browser panes unless device emulation, an editor, or home is active.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn browser_drag_exempt(app: &App, plugin: &str, tab_id: &str) -> bool {
    let b = crate::surfaces::browser::PLUGIN;
    plugin == b && rune::Tracked::untracked(&app.plugins).is_builtin_plugin(b) && !super::editors::plugin_focused(app, b)
        && tab_id.parse::<u64>().is_ok_and(|id| rune::Tracked::untracked(&app.workspace_panes.browser).host.tab(id).is_some_and(|t| t.device.is_none() && !t.url.is_empty() && t.url != "about:blank"))
}
#[cfg(target_arch = "wasm32")]
pub(super) fn browser_drag_exempt(_: &App, _: &str, _: &str) -> bool { false }

/// Skip 32 pt drag commits for built-in terminal panes so drags hold the drag-start grid size and
/// emit a single `ensure_fit` PTY resize on `Phase::Up`.
pub(super) fn terminal_drag_exempt(app: &App, plugin: &str) -> bool {
    let t = crate::surfaces::terminal::PLUGIN;
    plugin == t && rune::Tracked::untracked(&app.plugins).is_builtin_plugin(t)
}
/// Skip 32 pt drag commits for the built-in context panel so drags hold breakpoints while its fluid flex mosaic scales; thresholds settle on `Phase::Up`.
pub(super) fn context_drag_exempt(app: &App, plugin: &str) -> bool { plugin == "context" && rune::Tracked::untracked(&app.plugins).is_builtin_plugin(plugin) }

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

/// A tab's content.
pub fn render(app: &App, p: &Pal, ctx: &PanelViewCtx) -> El {
    engine::ready(app).map_or_else(rune::el, |e| (e.panel_render)(app, p, ctx))
}

/// A tab's own label in the strip (`PanelSpec.label`).
pub fn tab_lead(app: &App, p: &Pal, plugin: &str, tab: &PanelTabDesc, selected: bool) -> Option<El> {
    engine::ready(app).and_then(|e| (e.panel_tab_lead)(app, p, plugin, tab, selected))
}

/// Version stamp of `tab`'s custom strip label (`None` when the tab draws the standard icon + title).
pub fn tab_lead_stamp(app: &App, p: &Pal, plugin: &str, tab: &PanelTabDesc, selected: bool) -> Option<u64> {
    engine::ready(app).and_then(|e| (e.panel_tab_lead_stamp)(app, p, plugin, tab, selected))
}

/// The plugin's `+` and New tab entries: each single panel that wants a launcher, then its
/// `session.panel` menu items (`menu:<key>`).
pub fn launchers(app: &App, ctx: &PanelSessionCtx) -> Vec<PanelLauncherDesc> {
    engine::ready(app).map_or_else(|| asleep_launchers(app, ctx), |e| (e.panel_launchers)(app, ctx))
}

pub(in crate::plugin_host) fn launchers_impl(app: &App, ctx: &PanelSessionCtx<'_>) -> Vec<PanelLauncherDesc> {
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
    if let Some(e) = engine::ready(app) {
        (e.panel_focused)(app, plugin, session, tab, restored);
    }
}

pub(in crate::plugin_host) fn focused_impl(app: &mut App, plugin: &str, session: &str, tab: &str, restored: bool) {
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
    #[cfg(not(target_arch = "wasm32"))]
    if plugin == crate::surfaces::browser::PLUGIN
        && let Ok(id) = tab.parse::<u64>()
    {
        app.workspace_panes.browser.closing_tabs.insert(id);
    }
    if let Some(e) = engine::ready(app) {
        (e.panel_closed)(app, plugin, session, tab, tx);
    }
}

pub(in crate::plugin_host) fn closed_impl(app: &mut App, plugin: &str, session: &str, tab: &str, tx: &mut Tx) {
    let Some((i, _, is_instance, f)) = find_panel_fn(app, plugin, tab, "onClose") else { return };
    let data = props(app, is_instance, session, tab, false, "side", (0.0, 0.0));
    commands::spawn(app, i, &f, &[data], tx);
}

/// What Recently closed keeps of `tab`: what its panel's `closedTab` answers (nothing for nil),
/// else its panel's `closed`, else the tab's own title.
pub fn closed_info(app: &App, plugin: &str, session: &str, tab: &PanelTabDesc) -> ClosedTabInfo {
    engine::ready(app).map_or(ClosedTabInfo::Default, |e| (e.panel_closed_info)(app, plugin, session, tab))
}

pub(in crate::plugin_host) fn closed_info_impl(app: &App, plugin: &str, session: &str, tab: &PanelTabDesc) -> ClosedTabInfo {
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
    engine::ready(app).is_some_and(|e| (e.panel_restore)(app, plugin, session, tab, data, tx))
}

pub(in crate::plugin_host) fn restore_impl(app: &mut App, plugin: &str, session: &str, tab: &str, data: Option<&str>, tx: &mut Tx) -> bool {
    let Some((i, _, is_instance, f)) = find_panel_fn(app, plugin, tab, "restore") else { return false };
    let props = props(app, is_instance, session, tab, false, "side", (0.0, 0.0));
    let data_arg = data.map_or(Data::Nil, |d| Data::String(d.to_owned()));
    commands::spawn(app, i, &f, &[props, data_arg], tx);
    true
}

/// Whether one of the plugin's panels asks for the wider session minimum now.
pub fn wide(app: &App, plugin: &str) -> bool {
    engine::ready(app).is_some_and(|e| (e.panel_wide)(app, plugin))
}

pub(in crate::plugin_host) fn wide_impl(app: &App, plugin: &str) -> bool {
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
        with_prefixed_key("wide:", &id, |k| answer_impl(app, i, k, &f, &[])) == Some(Data::Bool(true))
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
    engine::ready(app).map_or_else(Vec::new, |e| (e.panel_narrow_views)(app, session))
}

pub(in crate::plugin_host) fn narrow_views_impl(app: &App, session: &str) -> Vec<(String, opencode_plugin_spec::PanelMobileView)> {
    let plugins = rune::Tracked::untracked(&app.plugins);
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
    match instance {
        Some(i) if !i.is_empty() => crate::panels::panel_key(plugin, i),
        _ => crate::panels::panel_key(plugin, panel),
    }
}
