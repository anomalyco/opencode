//! Plugin shell slots rendered into Desktop chrome: `window.bottom`, `window.right`, `window.overlay`,
//! `session.header`, `session.location.menu`, `session.panel.*`, `home.main`,
//! `new-session.composer.after`, `session.message.footer`, `session.message.menu`,
//! `sidebar.section`, and `sidebar.header`. Every slot goes through
//! [`surfaces::render_opt`](super::surfaces::render_opt), so idle frames enter zero JS VMs and
//! `null`/`undefined` returns emit no empty wrappers.

use std::hash::{Hash, Hasher};

use opencode_plugin_spec::{SlotName, SlotSpec};
use rune::{El, el};
use rune_psychoscript::{Data, JsFn};

use super::surfaces::{each, render_opt, render_opt_hashed, want_asleep};
use crate::App;
use crate::palette::Pal;
use crate::plugin_host::Tier;
use crate::plugin_host::services::map;
use crate::route::Route;

/// True when any listed plugin contributes a slot at `at`.
pub fn has_slot(app: &App, at: SlotName) -> bool {
    app.plugins
        .listed()
        .any(|(_, p)| p.half.contribs.borrow().slots.iter().any(|s| s.spec.at == at))
}

/// True when at least one currently running plugin contributes a slot at `at`.
/// Used by shell views so unmounted/dormant edge slots read zero layout sizes on window resize.
pub fn has_running_slot(app: &App, at: SlotName) -> bool {
    app.plugins
        .running()
        .any(|(_, p)| p.half.contribs.borrow().slots.iter().any(|s| s.spec.at == at))
}

/// Output of rendering a global window edge slot (`window.bottom` or `window.right`).
pub struct WindowSlotRender {
    pub elements: Vec<El>,
    /// True strictly when the live bundled `"perf"` plugin returned a non-null element on this
    /// pass (including memo hits), distinguishing it from other edge-slot contributors (`debug`).
    pub perf_rendered: bool,
}

/// Renders a window-level edge slot (`window.bottom` or `window.right`) with a session-independent
/// surface key (`slot:{name}:{spec.id}`, matching `window.overlay`), while still forwarding the
/// active `sessionId` and `directory` so session-aware bars (`plugins/debug`) refresh on switch.
pub fn window_slot(
    app: &App,
    p: &Pal,
    at: SlotName,
    session_id: Option<&str>,
    dims: Option<[f32; 2]>,
) -> WindowSlotRender {
    let name = at.as_str();
    let found = find_slots(app, name);
    // Avoid allocating `active_context` / `Data::Map` when every contributor is dormant (`f == None`).
    if !found.iter().any(|(_, (_, f))| f.is_some()) {
        return WindowSlotRender { elements: Vec::new(), perf_rendered: false };
    }
    let (server, active_dir) = active_context(app);
    let sid = session_id.filter(|s| !s.is_empty());
    let dir = sid.and_then(|id| app.session(id).map(|s| s.directory.clone())).or(active_dir);
    let mut props = map([
        ("server", opt_str(Some(server))),
        ("directory", opt_str(dir.as_deref())),
        ("sessionId", opt_str(sid)),
    ]);
    // Preserve `1.x` `window.bottom` slot props (`active`, `compact`, `shown`) for existing plugins.
    if at == SlotName::WindowBottom
        && let Data::Map(m) = &mut props
    {
        m.insert("active".into(), Data::Bool(true));
        m.insert("compact".into(), Data::Bool(false));
        m.insert("shown".into(), Data::Bool(true));
    }
    if let (Some([w, h]), Data::Map(m)) = (dims, &mut props) {
        if w.is_finite() && w > 0.0 {
            m.insert("width".into(), Data::Number(f64::from(w)));
        }
        if h.is_finite() && h > 0.0 {
            m.insert("height".into(), Data::Number(f64::from(h)));
        }
    }
    let mut perf_rendered = false;
    let mut all = found
        .into_iter()
        .filter_map(|(i, (spec, f))| {
            let key = format!("slot:{name}:{}", spec.id);
            let built = render_opt_hashed(app, p, i, &key, &f?, props.clone(), None)?;
            let plugin = &app.plugins.list[i];
            if plugin.tier == Tier::Bundled && plugin.manifest.id == "perf" {
                perf_rendered = true;
            }
            Some((spec.order.unwrap_or(0), built))
        })
        .collect::<Vec<_>>();
    all.sort_by_key(|(order, _)| *order);
    let elements = all.into_iter().map(|(_, built)| built).collect();
    WindowSlotRender { elements, perf_rendered }
}

/// Scoped memo version for `session.message.footer` rows: `0` when no plugin registers that slot
/// (so finished timeline footers stay cached), otherwise hashes only the contributing plugins,
/// epoch, reduced-motion state, and any active footer rich tooltip.
pub fn message_footer_version(app: &App) -> u64 {
    let mut any = false;
    let mut h = std::hash::DefaultHasher::new();
    for (_, p) in app.plugins.listed() {
        if p.half.contribs.borrow().slots.iter().any(|s| s.spec.at == SlotName::SessionMessageFooter) {
            any = true;
            p.half.surface_version(p.script()).hash(&mut h);
        }
    }
    if !any {
        return 0;
    }
    crate::plugin_host::epoch().hash(&mut h);
    (*app.appearance_state.reduced_motion).hash(&mut h);
    super::tooltip::slot_version(app, "slot:session.message.footer:").hash(&mut h);
    h.finish().max(1)
}

fn find_slots(app: &App, name: &str) -> Vec<(usize, (SlotSpec, Option<JsFn>))> {
    let found = each::<(), _>(app, |c| {
        c.slots
            .iter()
            .filter(|s| s.spec.at.as_str() == name)
            .map(|s| (s.spec.clone(), s.f("render").cloned()))
            .collect()
    });
    want_asleep(app, &found, true);
    found
}

fn render_ordered(
    app: &App,
    p: &Pal,
    found: Vec<(usize, (SlotSpec, Option<JsFn>))>,
    surface_key: impl Fn(&SlotSpec) -> String,
    props: Data,
    props_hash: Option<u64>,
) -> Vec<El> {
    let mut all = found
        .into_iter()
        .filter_map(|(i, (spec, f))| {
            let key = surface_key(&spec);
            let built = render_opt_hashed(app, p, i, &key, &f?, props.clone(), props_hash)?;
            Some((spec.order.unwrap_or(0), built))
        })
        .collect::<Vec<_>>();
    all.sort_by_key(|(order, _)| *order);
    all.into_iter().map(|(_, built)| built).collect()
}

fn opt_str(v: Option<&str>) -> Data {
    v.filter(|s| !s.is_empty()).map_or(Data::Nil, |s| Data::String(s.to_owned()))
}

/// Active `(server, directory)` derived directly from the current route.
fn active_context(app: &App) -> (&str, Option<String>) {
    match &*app.route {
        Route::Session { id, .. } => {
            let server = app.tab(id).map(|t| t.server.as_str()).unwrap_or_else(|| crate::servers::runtime::active(app).as_str());
            let dir = app.session(id).map(|s| s.directory.clone());
            (server, dir)
        }
        Route::Draft(id) => {
            let server = app.tab(id).map(|t| t.server.as_str()).unwrap_or_else(|| crate::servers::runtime::active(app).as_str());
            let dir = app.composer_directory();
            (server, (!dir.is_empty()).then_some(dir))
        }
        Route::Home | Route::Automations => {
            let server = crate::servers::runtime::active(app).as_str();
            let dir = app.home_selected().map(|p| p.directory.clone());
            (server, dir)
        }
    }
}

/// What plugins put in session shell slot `name` (e.g. `session.header`): `active` for the
/// routed session, `compact` in a narrow header. In `order`.
pub fn slot_with(app: &App, p: &Pal, name: &str, session: &str, active: bool, compact: bool) -> Vec<El> {
    let directory = app.session(session).map_or("", |s| s.directory.as_str()).to_owned();
    let found = find_slots(app, name);
    let props = map([
        ("sessionId", Data::String(session.to_owned())),
        ("directory", Data::String(directory)),
        ("active", Data::Bool(active)),
        ("compact", Data::Bool(compact)),
        ("shown", Data::Bool(true)),
    ]);
    render_ordered(app, p, found, |spec| format!("slot:{name}:{}:{session}", spec.id), props, None)
}

/// What plugins put in a side-panel New tab slot (`session.panel.new`, `session.panel.new.list`).
pub fn new_tab_slot(
    app: &App,
    p: &Pal,
    name: &str,
    session: &str,
    pane: &str,
    width: f32,
    focus_token: Option<u64>,
) -> Vec<El> {
    let directory = app.session(session).map_or("", |s| s.directory.as_str()).to_owned();
    let found = find_slots(app, name);
    let mut props = map([
        ("sessionId", Data::String(session.to_owned())),
        ("directory", Data::String(directory)),
        ("pane", Data::String(pane.to_owned())),
        ("width", Data::Number(f64::from(width))),
    ]);
    if let (Some(tok), Data::Map(m)) = (focus_token, &mut props) {
        m.insert("focusToken".into(), Data::Integer(tok as i64));
    }
    render_ordered(app, p, found, |spec| format!("slot:{name}:{}:{session}:{pane}", spec.id), props, None)
}

/// Plugins' `home.main` slot content on the Home view.
pub fn home_main_slots(app: &App, p: &Pal) -> Vec<El> {
    let found = find_slots(app, SlotName::HomeMain.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let props = map([
        ("server", opt_str(Some(crate::servers::runtime::active(app).as_str()))),
        ("directory", opt_str(app.home_selected().map(|proj| proj.directory.as_str()))),
    ]);
    render_ordered(app, p, found, |spec| format!("slot:home.main:{}", spec.id), props, None)
}

/// Plugins' `new-session.composer.after` slot content directly below the draft composer.
pub fn draft_composer_after_slots(app: &App, p: &Pal) -> Vec<El> {
    let found = find_slots(app, SlotName::NewSessionComposerAfter.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let (server, dir) = active_context(app);
    let props = map([
        ("server", opt_str(Some(server))),
        ("directory", opt_str(dir.as_deref())),
    ]);
    render_ordered(app, p, found, |spec| format!("slot:new-session.composer.after:{}", spec.id), props, None)
}

/// Plugins' `session.message.footer` slot content beneath an assistant turn in the timeline.
pub fn message_footer_slots(app: &App, p: &Pal, info: &session_view::timeline::MessageFooterInfo<'_>) -> Vec<El> {
    let found = find_slots(app, SlotName::SessionMessageFooter.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let props = map([
        ("sessionId", Data::String(info.session_id.to_owned())),
        ("messageId", Data::String(info.message_id.to_owned())),
        ("model", opt_str(info.model)),
        ("provider", opt_str(info.provider)),
        ("inputTokens", Data::Number(info.input_tokens as f64)),
        ("outputTokens", Data::Number(info.output_tokens as f64)),
        ("reasoningTokens", Data::Number(info.reasoning_tokens as f64)),
        ("cacheReadTokens", Data::Number(info.cache_read_tokens as f64)),
        ("cacheWriteTokens", Data::Number(info.cache_write_tokens as f64)),
        ("cost", Data::Number(info.cost)),
        ("steps", Data::Integer(i64::from(info.steps))),
        ("completed", Data::Bool(info.completed)),
    ]);
    let mut ph = std::hash::DefaultHasher::new();
    (
        info.session_id,
        info.message_id,
        info.model,
        info.provider,
        info.input_tokens,
        info.output_tokens,
        info.reasoning_tokens,
        info.cache_read_tokens,
        info.cache_write_tokens,
        info.cost.to_bits(),
        info.steps,
        info.completed,
    )
        .hash(&mut ph);
    let sid = info.session_id;
    let mid = info.message_id;
    render_ordered(app, p, found, |spec| format!("slot:session.message.footer:{}:{sid}:{mid}", spec.id), props, Some(ph.finish()))
}

/// Plugins' `session.message.menu` slot rows appended to a timeline message's menu.
pub fn message_menu_slots(app: &App, p: &Pal, session: &str, message: &str, role: &str, text: &str, text_hash: u64) -> Vec<El> {
    let found = find_slots(app, SlotName::SessionMessageMenu.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let props = map([
        ("sessionId", Data::String(session.to_owned())),
        ("messageId", Data::String(message.to_owned())),
        ("role", Data::String(role.to_owned())),
        ("text", Data::String(text.to_owned())),
    ]);
    let mut ph = std::hash::DefaultHasher::new();
    (session, message, role, text_hash).hash(&mut ph);
    render_ordered(app, p, found, |spec| format!("slot:session.message.menu:{}:{session}:{message}", spec.id), props, Some(ph.finish()))
}

/// Plugins' `sidebar.section` slot content in the left navigation sidebar.
pub fn sidebar_section_slots(app: &App, p: &Pal) -> Vec<El> {
    let found = find_slots(app, SlotName::SidebarSection.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let (server, dir) = active_context(app);
    let props = map([
        ("server", opt_str(Some(server))),
        ("directory", opt_str(dir.as_deref())),
    ]);
    render_ordered(app, p, found, |spec| format!("slot:sidebar.section:{}", spec.id), props, None)
}

/// Plugins' `sidebar.header` compact action slot content in the left navigation sidebar header.
pub fn sidebar_header_slots(app: &App, p: &Pal) -> Vec<El> {
    let found = find_slots(app, SlotName::SidebarHeader.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let (server, dir) = active_context(app);
    let props = map([
        ("server", opt_str(Some(server))),
        ("directory", opt_str(dir.as_deref())),
    ]);
    render_ordered(app, p, found, |spec| format!("slot:sidebar.header:{}", spec.id), props, None)
}

/// Plugins' `window.overlay` full-window overlays drawn in `overlays::layer::PLUGIN_TOP`.
pub fn window_overlay_slots(app: &App, p: &Pal) -> Vec<El> {
    let found = find_slots(app, SlotName::WindowOverlay.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let (server, dir) = active_context(app);
    let props = map([
        ("server", opt_str(Some(server))),
        ("directory", opt_str(dir.as_deref())),
        ("sessionId", opt_str(app.active_session_id())),
    ]);
    let mut all = found
        .into_iter()
        .filter_map(|(i, (spec, f))| {
            let built = render_opt(app, p, i, &format!("slot:window.overlay:{}", spec.id), &f?, props.clone())?;
            let plugin_id = app.plugins.list[i].manifest.id.as_str();
            // Positioned full-window without `.hit()`, so pointer events pass through empty areas
            // to window chrome underneath unless the plugin's own child takes input.
            let layer = el()
                .key(format!("plugin-window-overlay-{plugin_id}-{}", spec.id))
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .child(built);
            Some((spec.order.unwrap_or(0), layer))
        })
        .collect::<Vec<_>>();
    all.sort_by_key(|(order, _)| *order);
    all.into_iter().map(|(_, built)| built).collect()
}
