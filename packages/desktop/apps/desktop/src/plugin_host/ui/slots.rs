//! Plugin shell slots rendered into Desktop chrome: `window.bottom`, `window.right`, `window.overlay`,
//! `session.header`, `session.location.menu`, `session.panel.*`, `home.main`,
//! `new-session.composer.after`, `session.message.footer`, `session.message.menu`,
//! `sidebar.section`, and `sidebar.header`, plus dependency-memoized `titlebar_items` and
//! `composer_pills`. Every slot goes through [`surfaces::render_opt_lazy`](super::surfaces::render_opt_lazy),
//! so idle frames enter zero JS VMs and construct zero `Data::Map` props on memo hits.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};

use opencode_plugin_spec::SlotName;
use rune::{El, Tx, col, el, row, text};
use rune_psychoscript::{Data, JsFn, Script};

use super::surfaces::{hash_dep_scoped, render_opt_lazy, stamp_surface_deps};
use crate::App;
use crate::palette::Pal;
use crate::plugin_host::Tier;
use crate::plugin_host::services::map;
use crate::plugin_host::{Half, Overlay, Plugin, commands, cx, dormant, epoch, requests};
use crate::route::Route;

/// Memoized decoded result of a reactive plugin `show()` callback (titlebar items, composer pills).
pub(crate) struct CachedView<T> {
    pub(crate) vm: Option<u64>,
    pub(crate) version: u64,
    pub(crate) deps: Vec<cx::Dep>,
    pub(crate) value: Option<T>,
}

pub(crate) type TitlebarAnswerCache = Vec<(&'static str, CachedView<opencode_plugin_spec::TitlebarItemView>)>;
pub(crate) type PillAnswerCache = Vec<((&'static str, String), CachedView<opencode_plugin_spec::ComposerPillView>)>;

type SlotHit = (usize, i64, Cow<'static, str>, Option<JsFn>);

fn hash_of(v: &impl Hash) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

fn hash_f64_bits(n: f64) -> u64 {
    if n == 0.0 {
        0.0f64.to_bits()
    } else if n.is_nan() {
        f64::NAN.to_bits()
    } else {
        n.to_bits()
    }
}

fn slot_id(plugin_id: &str, key: &'static str, spec_id: &str) -> Cow<'static, str> {
    match key.strip_prefix(plugin_id).and_then(|r| r.strip_prefix('.')) {
        Some(rest) if rest == spec_id => Cow::Borrowed(rest),
        _ => Cow::Owned(spec_id.to_owned()),
    }
}

/// True when any listed plugin contributes a slot at `at`.
pub fn has_slot(app: &App, at: SlotName) -> bool {
    rune::Tracked::untracked(&app.plugins)
        .listed()
        .any(|(_, p)| p.half.contribs.borrow().slots.iter().any(|s| s.spec.at == at))
}

/// True when at least one currently running plugin contributes a slot at `at`.
/// Used by shell views so unmounted/dormant edge slots read zero layout sizes on window resize.
pub fn has_running_slot(app: &App, at: SlotName) -> bool {
    rune::Tracked::untracked(&app.plugins)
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

/// Bundled `perf` renders window-global telemetry using only `props.width` / `props.height`;
/// skipping `(server, directory, sessionId)` keeps tab switches from rebuilding `plugin:perf`.
#[inline]
fn window_slot_needs_context(pl: &Plugin) -> bool {
    !(pl.tier == Tier::Bundled && pl.manifest.id == "perf")
}

/// Bundled `debug` returns `null` before reading `props.sessionId` while hidden (`empty`), so
/// once its deps are recorded it does not need session-context hashing until shown again.
#[inline]
fn window_slot_hashes_context(pl: &Plugin, is_empty: bool, has_deps: bool) -> bool {
    window_slot_needs_context(pl) && !(pl.tier == Tier::Bundled && pl.manifest.id == "debug" && is_empty && has_deps)
}

fn window_slot_context<'a>(app: &'a App, session_id: Option<&'a str>) -> (Option<&'a str>, Option<Cow<'a, str>>, Option<&'a str>) {
    let (server, active_dir) = active_context(app);
    let sid = norm_opt_str(session_id);
    let dir = sid.and_then(|id| app.session(id).map(|s| Cow::Borrowed(s.directory.as_str()))).or(active_dir).filter(|d| !d.is_empty());
    (norm_opt_str(Some(server)), dir, sid)
}

/// Scoped surface version for a single page-level slot (`home.main`, `new-session.composer.after`).
pub(crate) fn slot_surfaces_version(app: &App, at: SlotName) -> u64 {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let prefix = format!("slot:{}:", at.as_str());
    let mut h = std::hash::DefaultHasher::new();
    (epoch(), *app.appearance_state.reduced_motion, super::tooltip::slot_version(app, &prefix)).hash(&mut h);
    for (_, pl) in plugins.listed() {
        if !pl.half.contribs.borrow().slots.iter().any(|s| s.spec.at == at) { continue; }
        (pl.half.id.as_ref(), pl.running(), pl.half.surface_version(pl.script())).hash(&mut h);
        for (key, deps) in pl.half.reads.borrow().iter().filter(|(k, _)| k.starts_with(&prefix)) {
            key.hash(&mut h);
            for dep in deps { hash_dep_scoped(app, plugins, dep, &mut h); }
        }
    }
    h.finish()
}

/// Renders a window-level edge slot (`window.bottom` or `window.right`) inside its own
/// `rune::region_with` boundary with a session-independent surface key (`slot:{name}:{spec.id}`),
/// forwarding active `sessionId`, `directory`, and optional `dims` lazily only when needed.
pub fn window_slot(app: &App, p: &Pal, at: SlotName, session_id: Option<&str>, dims: Option<[f32; 2]>) -> WindowSlotRender {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let name = at.as_str();
    let mut vh = std::hash::DefaultHasher::new();
    let (mut any_live, mut any_visible, mut perf_visible, mut needs_context) = (false, false, false, false);
    for (_, pl) in plugins.listed() {
        let c = pl.half.contribs.borrow();
        let mut matched = false;
        let adopted = pl.adopted_script().is_some();
        let reads = pl.half.reads.borrow();
        let empty = pl.half.empty.borrow();
        let failed = pl.half.failed.borrow();
        for s in c.slots.iter().filter(|s| s.spec.at == at) {
            matched = true;
            if adopted && s.f("render").is_some() {
                any_live = true;
                (pl.half.id.as_ref(), pl.half.surface_version(pl.script()), s.spec.id.as_str(), s.spec.order).hash(&mut vh);
                let surf = format!("slot:{name}:{}", s.spec.id);
                let deps = reads.get(&surf);
                deps.is_some().hash(&mut vh);
                if let Some(deps) = deps {
                    for dep in deps { hash_dep_scoped(app, plugins, dep, &mut vh); }
                }
                let is_empty = empty.contains(&surf);
                if window_slot_hashes_context(pl, is_empty, deps.is_some()) { needs_context = true; }
                if !is_empty && !failed.contains(&surf) {
                    any_visible = true;
                    if pl.tier == Tier::Bundled && pl.manifest.id == "perf" { perf_visible = true; }
                }
            }
        }
        drop((failed, empty, reads, c));
        if matched && !pl.running() { dormant::want_now(app, &pl.manifest.id); }
    }
    if !any_live {
        return WindowSlotRender { elements: Vec::new(), perf_rendered: false };
    }
    let tip_prefix = match at {
        SlotName::WindowBottom => "slot:window.bottom:",
        SlotName::WindowRight => "slot:window.right:",
        _ => "slot:window.",
    };
    (epoch(), *app.appearance_state.reduced_motion, super::tooltip::slot_version(app, tip_prefix)).hash(&mut vh);
    let ctx = needs_context.then(|| window_slot_context(app, session_id));
    let ctx_refs = ctx.as_ref().map(|(s, d, id)| (*s, d.as_deref(), *id));
    let norm_dim = |v: f32| (v.is_finite() && v > 0.0).then(|| hash_f64_bits(f64::from(v)));
    let dims_key = dims.map(|[w, h]| (norm_dim(w), norm_dim(h)));
    let region_key = match at {
        SlotName::WindowBottom => "region-window-bottom",
        SlotName::WindowRight => "region-window-right",
        _ => "region-window-slot",
    };
    let inputs = ((p.theme, p.generation, p.dark), opencode_i18n::locale().id(), ctx_refs, dims_key, vh.finish());
    let built = rune::region_with(region_key, inputs, || {
        let found = find_slots(app, name);
        let is_bottom = at == SlotName::WindowBottom;
        let base_ph = hash_of(&(is_bottom, dims_key));
        let ctx_ph = ctx_refs.map(|(srv, dir_ref, sid)| hash_of(&(srv, dir_ref, sid, is_bottom, dims_key)));
        let mut perf_hit = false;
        let mut all = found
            .into_iter()
            .filter_map(|(i, order, id, f)| {
                let key = format!("slot:{name}:{id}");
                let plugin = &plugins.list[i];
                let slot_ctx = window_slot_needs_context(plugin);
                let hash_ctx = window_slot_hashes_context(
                    plugin,
                    plugin.half.empty.borrow().contains(&key),
                    plugin.half.reads.borrow().contains_key(&key),
                );
                let ph = if hash_ctx {
                    ctx_ph.unwrap_or_else(|| {
                        let (srv, dir, sid) = window_slot_context(app, session_id);
                        hash_of(&(srv, dir.as_deref(), sid, is_bottom, dims_key))
                    })
                } else {
                    base_ph
                };
                let built = render_opt_lazy(app, p, i, &key, &f?, ph, || {
                    let mut props = if !slot_ctx {
                        map([("server", Data::Nil), ("directory", Data::Nil), ("sessionId", Data::Nil)])
                    } else if let Some((srv, dir_ref, sid)) = ctx_refs {
                        map([("server", opt_str(srv)), ("directory", opt_str(dir_ref)), ("sessionId", opt_str(sid))])
                    } else {
                        let (srv, dir, sid) = window_slot_context(app, session_id);
                        map([("server", opt_str(srv)), ("directory", opt_str(dir.as_deref())), ("sessionId", opt_str(sid))])
                    };
                    if is_bottom && let Data::Map(m) = &mut props {
                        m.insert("active".into(), Data::Bool(true));
                        m.insert("compact".into(), Data::Bool(false));
                        m.insert("shown".into(), Data::Bool(true));
                    }
                    if let (Some([w, h]), Data::Map(m)) = (dims, &mut props) {
                        if w.is_finite() && w > 0.0 { m.insert("width".into(), Data::Number(f64::from(w))); }
                        if h.is_finite() && h > 0.0 { m.insert("height".into(), Data::Number(f64::from(h))); }
                    }
                    props
                })?;
                if plugin.tier == Tier::Bundled && plugin.manifest.id == "perf" { perf_hit = true; }
                Some((order, built))
            })
            .collect::<Vec<_>>();
        if all.len() > 1 { all.sort_by_key(|(order, _)| *order); }
        any_visible = !all.is_empty();
        perf_visible = perf_hit;
        let box_el = if is_bottom { col().w_full() } else { row().h_full() };
        box_el.key(region_key).children(all.into_iter().map(|(_, el)| el))
    });
    WindowSlotRender { elements: if any_visible { vec![built] } else { Vec::new() }, perf_rendered: perf_visible }
}

/// Scoped memo version for `session.message.footer` rows: `0` when no plugin registers that slot
/// (so finished timeline footers stay cached), otherwise hashes only the contributing plugins,
/// epoch, reduced-motion state, active `Dep::TimelineActive` anchor (when read), and footer tooltips.
pub fn message_footer_version(app: &App) -> u64 {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let (mut any, mut reads_timeline_active) = (false, false);
    let mut h = std::hash::DefaultHasher::new();
    for (_, p) in plugins.listed() {
        if p.half.contribs.borrow().slots.iter().any(|s| s.spec.at == SlotName::SessionMessageFooter) {
            any = true;
            p.half.surface_version(p.script()).hash(&mut h);
            if !reads_timeline_active {
                reads_timeline_active = p
                    .half
                    .reads
                    .borrow()
                    .iter()
                    .any(|(k, deps)| k.starts_with("slot:session.message.footer:") && deps.contains(&cx::Dep::TimelineActive));
            }
        }
    }
    if !any {
        return 0;
    }
    if reads_timeline_active {
        (
            crate::plugin_host::services::timeline::active_version(),
            crate::plugin_host::services::timeline::active_anchor_stamp(app),
        )
            .hash(&mut h);
    }
    epoch().hash(&mut h);
    (*app.appearance_state.reduced_motion).hash(&mut h);
    super::tooltip::slot_version(app, "slot:session.message.footer:").hash(&mut h);
    h.finish().max(1)
}

fn find_slots(app: &App, name: &str) -> Vec<SlotHit> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let mut found = Vec::new();
    for (i, p) in plugins.listed() {
        let c = p.half.contribs.borrow();
        let mut matched = false;
        for s in c.slots.iter().filter(|s| s.spec.at.as_str() == name) {
            matched = true;
            found.push((i, s.spec.order.unwrap_or(0), slot_id(&p.half.id, s.key, &s.spec.id), s.f("render").cloned()));
        }
        drop(c);
        if matched && !p.running() {
            dormant::want_now(app, &p.manifest.id);
        }
    }
    found
}

fn render_ordered(
    app: &App,
    p: &Pal,
    found: Vec<SlotHit>,
    surface_key: impl Fn(&str) -> String,
    props_hash: u64,
    build_props: impl Fn() -> Data,
) -> Vec<El> {
    let mut all = found
        .into_iter()
        .filter_map(|(i, order, id, f)| {
            let key = surface_key(&id);
            let built = render_opt_lazy(app, p, i, &key, &f?, props_hash, &build_props)?;
            Some((order, built))
        })
        .collect::<Vec<_>>();
    if all.len() > 1 {
        all.sort_by_key(|(order, _)| *order);
    }
    all.into_iter().map(|(_, built)| built).collect()
}

fn opt_str(v: Option<&str>) -> Data {
    v.filter(|s| !s.is_empty()).map_or(Data::Nil, |s| Data::String(s.to_owned()))
}

fn norm_opt_str(v: Option<&str>) -> Option<&str> {
    v.filter(|s| !s.is_empty())
}

/// Active `(server, directory)` derived directly from the current route.
fn active_context(app: &App) -> (&str, Option<Cow<'_, str>>) {
    match &*app.route {
        Route::Session { id, .. } => {
            let server = app.tab(id).map(|t| t.server.as_str()).unwrap_or_else(|| crate::servers::runtime::active(app).as_str());
            let dir = app.session(id).map(|s| Cow::Borrowed(s.directory.as_str()));
            (server, dir)
        }
        Route::Draft(id) => {
            let server = app.tab(id).map(|t| t.server.as_str()).unwrap_or_else(|| crate::servers::runtime::active(app).as_str());
            let dir = app.composer_directory();
            (server, (!dir.is_empty()).then_some(Cow::Owned(dir)))
        }
        Route::Home | Route::Automations => {
            let server = crate::servers::runtime::active(app).as_str();
            let dir = app.home_selected().map(|p| Cow::Borrowed(p.directory.as_str()));
            (server, dir)
        }
    }
}

/// What plugins put in session shell slot `name` (e.g. `session.header`): `active` for the
/// routed session, `compact` in a narrow header. In `order`.
pub fn slot_with(app: &App, p: &Pal, name: &str, session: &str, active: bool, compact: bool) -> Vec<El> {
    let found = find_slots(app, name);
    if found.is_empty() {
        return Vec::new();
    }
    let directory = app.session(session).map_or("", |s| s.directory.as_str());
    let ph = hash_of(&(session, directory, active, compact, true));
    render_ordered(app, p, found, |id| format!("slot:{name}:{id}:{session}"), ph, || {
        map([
            ("sessionId", Data::String(session.to_owned())),
            ("directory", Data::String(directory.to_owned())),
            ("active", Data::Bool(active)),
            ("compact", Data::Bool(compact)),
            ("shown", Data::Bool(true)),
        ])
    })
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
    let found = find_slots(app, name);
    if found.is_empty() {
        return Vec::new();
    }
    let directory = app.session(session).map_or("", |s| s.directory.as_str());
    let drag_key = format!("slot:{name}:{session}:{pane}");
    let width = super::panels::held_pane_width(app, &drag_key, width, pane == "bottom");
    let w_bits = hash_f64_bits(f64::from(width));
    let ph = hash_of(&(session, directory, pane, w_bits, focus_token));
    render_ordered(app, p, found, |id| format!("slot:{name}:{id}:{session}:{pane}"), ph, || {
        let mut props = map([
            ("sessionId", Data::String(session.to_owned())),
            ("directory", Data::String(directory.to_owned())),
            ("pane", Data::String(pane.to_owned())),
            ("width", Data::Number(f64::from(width))),
        ]);
        if let (Some(tok), Data::Map(m)) = (focus_token, &mut props) {
            m.insert("focusToken".into(), Data::Integer(tok as i64));
        }
        props
    })
}

/// Plugins' `home.main` slot content on the Home view.
pub fn home_main_slots(app: &App, p: &Pal) -> Vec<El> {
    let found = find_slots(app, SlotName::HomeMain.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let server = norm_opt_str(Some(crate::servers::runtime::active(app).as_str()));
    let dir = norm_opt_str(app.home_selected().map(|proj| proj.directory.as_str()));
    let ph = hash_of(&(server, dir));
    render_ordered(app, p, found, |id| format!("slot:home.main:{id}"), ph, || {
        map([("server", opt_str(server)), ("directory", opt_str(dir))])
    })
}

/// Plugins' `new-session.composer.after` slot content directly below the draft composer.
pub fn draft_composer_after_slots(app: &App, p: &Pal) -> Vec<El> {
    let found = find_slots(app, SlotName::NewSessionComposerAfter.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let (server, dir) = active_context(app);
    let (srv, dir_ref) = (norm_opt_str(Some(server)), norm_opt_str(dir.as_deref()));
    let ph = hash_of(&(srv, dir_ref));
    render_ordered(app, p, found, |id| format!("slot:new-session.composer.after:{id}"), ph, || {
        map([("server", opt_str(srv)), ("directory", opt_str(dir_ref))])
    })
}

/// Plugins' `session.message.footer` slot content beneath an assistant turn in the timeline.
pub fn message_footer_slots(app: &App, p: &Pal, info: &session_view::timeline::MessageFooterInfo<'_>) -> Vec<El> {
    let found = find_slots(app, SlotName::SessionMessageFooter.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let ph = hash_of(&(
        info.session_id,
        info.message_id,
        info.model,
        info.provider,
        info.input_tokens,
        info.output_tokens,
        info.reasoning_tokens,
        info.cache_read_tokens,
        info.cache_write_tokens,
        hash_f64_bits(info.cost),
        info.steps,
        info.completed,
    ));
    let sid = info.session_id;
    let mid = info.message_id;
    render_ordered(app, p, found, |id| format!("slot:session.message.footer:{id}:{sid}:{mid}"), ph, || {
        map([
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
        ])
    })
}

/// Plugins' `session.message.menu` slot rows appended to a timeline message's menu.
pub fn message_menu_slots(app: &App, p: &Pal, session: &str, message: &str, role: &str, text_body: &str, text_hash: u64) -> Vec<El> {
    let found = find_slots(app, SlotName::SessionMessageMenu.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let ph = hash_of(&(session, message, role, text_hash));
    render_ordered(app, p, found, |id| format!("slot:session.message.menu:{id}:{session}:{message}"), ph, || {
        map([
            ("sessionId", Data::String(session.to_owned())),
            ("messageId", Data::String(message.to_owned())),
            ("role", Data::String(role.to_owned())),
            ("text", Data::String(text_body.to_owned())),
        ])
    })
}

/// Plugins' `sidebar.section` slot content in the left navigation sidebar.
pub fn sidebar_section_slots(app: &App, p: &Pal) -> Vec<El> {
    let found = find_slots(app, SlotName::SidebarSection.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let (server, dir) = active_context(app);
    let (srv, dir_ref) = (norm_opt_str(Some(server)), norm_opt_str(dir.as_deref()));
    let ph = hash_of(&(srv, dir_ref));
    render_ordered(app, p, found, |id| format!("slot:sidebar.section:{id}"), ph, || {
        map([("server", opt_str(srv)), ("directory", opt_str(dir_ref))])
    })
}

/// Plugins' `sidebar.header` compact action slot content in the left navigation sidebar header.
pub fn sidebar_header_slots(app: &App, p: &Pal) -> Vec<El> {
    let found = find_slots(app, SlotName::SidebarHeader.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let (server, dir) = active_context(app);
    let (srv, dir_ref) = (norm_opt_str(Some(server)), norm_opt_str(dir.as_deref()));
    let ph = hash_of(&(srv, dir_ref));
    render_ordered(app, p, found, |id| format!("slot:sidebar.header:{id}"), ph, || {
        map([("server", opt_str(srv)), ("directory", opt_str(dir_ref))])
    })
}

/// Plugins' `window.overlay` full-window overlays drawn in `overlays::layer::PLUGIN_TOP`.
pub fn window_overlay_slots(app: &App, p: &Pal) -> Vec<El> {
    let found = find_slots(app, SlotName::WindowOverlay.as_str());
    if found.is_empty() {
        return Vec::new();
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let (server, dir) = active_context(app);
    let (srv, dir_ref, sid) = (norm_opt_str(Some(server)), norm_opt_str(dir.as_deref()), norm_opt_str(app.active_session_id()));
    let ph = hash_of(&(srv, dir_ref, sid));
    let mut all = found
        .into_iter()
        .filter_map(|(i, order, id, f)| {
            let built = render_opt_lazy(app, p, i, &format!("slot:window.overlay:{id}"), &f?, ph, || {
                map([("server", opt_str(srv)), ("directory", opt_str(dir_ref)), ("sessionId", opt_str(sid))])
            })?;
            let plugin_id = plugins.list[i].manifest.id.as_str();
            // Positioned full-window without `.hit()`, so pointer events pass through empty areas
            // to window chrome underneath unless the plugin's own child takes input.
            let layer = el()
                .key(format!("plugin-window-overlay-{plugin_id}-{id}"))
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .child(built);
            Some((order, layer))
        })
        .collect::<Vec<_>>();
    if all.len() > 1 {
        all.sort_by_key(|(order, _)| *order);
    }
    all.into_iter().map(|(_, built)| built).collect()
}

// ---- Memoized titlebar items & composer pills --------------------------------------------------

fn view_stamp(app: &App, half: &Half, script: &Script, extra: u64, deps: &[cx::Dep]) -> u64 {
    let plugins = rune::Tracked::untracked(&app.plugins);
    hash_of(&(half.surface_version(Some(script)), epoch(), extra, stamp_surface_deps(app, plugins, deps)))
}

/// Titlebar items: each plugin's dependency-memoized `show()` answer as a
/// [`titlebar_pill`](super::titlebar_pill), in the titlebar or, `vertical`, the sidebar's footer.
fn titlebar_pills(app: &App, p: &Pal, vertical: bool) -> Vec<El> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let (mut vm_h, mut has_any) = (std::hash::DefaultHasher::new(), false);
    for (_, pl) in plugins.listed() {
        let c = pl.half.contribs.borrow();
        if !c.titlebar_items.is_empty() {
            has_any = true;
            (pl.half.id.as_ref(), pl.half.adopted_vm.get(), c.titlebar_items.len()).hash(&mut vm_h);
            for t in &c.titlebar_items {
                t.key.hash(&mut vm_h);
            }
        }
    }
    let vms = if has_any { vm_h.finish().max(1) } else { 0 };
    if plugins.titlebar_vms.replace(vms) != vms {
        plugins.titlebar_answers.borrow_mut().retain(|(k, e)| {
            plugins.listed().any(|(_, pl)| {
                pl.half.adopted_vm.get() == e.vm && pl.half.contribs.borrow().titlebar_items.iter().any(|t| t.key == *k)
            })
        });
        crate::plugin_host::services::timeline::invalidate_reader_cache();
    }
    if !has_any {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (i, pl) in plugins.listed() {
        let c = pl.half.contribs.borrow();
        let count = c.titlebar_items.len();
        if count == 0 {
            continue;
        }
        if !pl.running() {
            drop(c);
            dormant::want(app, &pl.manifest.id);
            continue;
        }
        let Some(script) = pl.adopted_script() else { continue };
        let vm = script.vm_id();
        drop(c);
        for idx in 0..count {
            let Some(key) = pl.half.contribs.borrow().titlebar_items.get(idx).map(|t| t.key) else { continue };
            let hit = plugins
                .titlebar_answers
                .borrow()
                .iter()
                .find(|(k, e)| *k == key && e.vm == vm && e.version == view_stamp(app, &pl.half, script, 0, &e.deps))
                .map(|(_, e)| e.value.clone());
            let view = match hit {
                Some(v) => v,
                None => {
                    let show = pl.half.contribs.borrow().titlebar_items.get(idx).and_then(|t| t.f("show").cloned());
                    let Some(show) = show else { continue };
                    let (raw, deps) = cx::recording(|| cx::enter(app, || script.eval_fn(&show, &[]).ok()));
                    let value: Option<opencode_plugin_spec::TitlebarItemView> = raw.and_then(|d| d.decode().ok());
                    let entry = CachedView { vm, version: view_stamp(app, &pl.half, script, 0, &deps), deps, value: value.clone() };
                    let mut cache = plugins.titlebar_answers.borrow_mut();
                    if let Some(slot) = cache.iter_mut().find(|(k, _)| *k == key) {
                        slot.1 = entry;
                    } else {
                        cache.push((key, entry));
                    }
                    crate::plugin_host::services::timeline::invalidate_reader_cache();
                    value
                }
            };
            let Some(view) = view else { continue };
            let run = pl.half.contribs.borrow().titlebar_items.get(idx).and_then(|t| t.f("run").cloned());
            let icon = view
                .icon
                .as_deref()
                .map_or(&super::titlebar_pill::DOWNLOAD, |name| crate::plugin_host::icons::resolve(&pl.manifest.id, name));
            let pill = super::titlebar_pill::Pill { key, label: view.label, title: view.title, icon, busy: view.busy == Some(true) };
            let press = run.map(|run| move |s: &mut App, tx: &mut Tx| commands::spawn(s, i, &run, &[], tx));
            out.push(super::titlebar_pill::view(app, p, vertical, pill, press));
        }
    }
    out
}

/// Titlebar items at the trailing end of the horizontal titlebar row (`WindowTitlebar::trailing`),
/// including narrow windows regardless of tab layout (`shell.tsx:61`, `titlebar.tsx:1049-1053`).
/// In wide side tabs and the inbox, they belong in the sidebar's footer ([`sidebar_items`]).
pub fn titlebar_items(app: &App, p: &Pal) -> Option<El> {
    let chrome = crate::view::chrome();
    if chrome.row_h <= 0.0 || chrome.layout != crate::layout_state::TabLayout::Horizontal {
        return None;
    }
    let items = titlebar_pills(app, p, false);
    if items.is_empty() {
        return None;
    }
    Some(row().key("plugin-titlebar-items").gap(6.0).center_y().no_window_drag().children(items))
}

/// The sidebar's footer of titlebar items, in side tabs and the inbox (`vertical-tabs-footer`):
/// 8 under the list, a column of pills.
pub fn sidebar_items(app: &App, p: &Pal) -> Option<El> {
    let items = titlebar_pills(app, p, true);
    (!items.is_empty()).then(|| col().key("vertical-tabs-footer").mt(8.0).w_full().items_start().children(items))
}

/// Returns `(version, view)` for composer pill `key` on `(session, directory)`, running `show()`
/// only when the plugin's `surface_version`, `epoch()`, `directory`, or a recorded `cx::Dep` moved.
pub(super) fn cached_composer_pill(
    app: &App,
    pl: &Plugin,
    script: &Script,
    key: &'static str,
    session: &str,
    directory: &str,
    get_show: impl FnOnce() -> Option<JsFn>,
) -> Option<(u64, opencode_plugin_spec::ComposerPillView)> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let vm = script.vm_id();
    let dir_h = hash_of(&directory);
    if let Some((ver, val)) = plugins
        .pill_answers
        .borrow()
        .iter()
        .find(|((k, sid), e)| *k == key && sid == session && e.vm == vm && e.version == view_stamp(app, &pl.half, script, dir_h, &e.deps))
        .map(|(_, e)| (e.version, e.value.clone()))
    {
        return val.map(|v| (ver, v));
    }
    let show = get_show()?;
    let props = map([("sessionId", Data::String(session.to_owned())), ("directory", Data::String(directory.to_owned()))]);
    let (raw, deps) = cx::recording(|| cx::enter(app, || script.eval_fn(&show, std::slice::from_ref(&props)).ok()));
    let value: Option<opencode_plugin_spec::ComposerPillView> = raw.and_then(|d| d.decode().ok());
    let ver = view_stamp(app, &pl.half, script, dir_h, &deps);
    let entry = CachedView { vm, version: ver, deps, value: value.clone() };
    crate::plugin_host::services::timeline::invalidate_reader_cache();
    let mut cache = plugins.pill_answers.borrow_mut();
    if let Some(slot) = cache.iter_mut().find(|((k, sid), _)| *k == key && sid == session) {
        slot.1 = entry;
    } else {
        if cache.len() > 32 {
            let open_sid = match &plugins.overlay {
                Overlay::PillMenu { data: Data::Map(m), .. } => match m.get("sessionId") {
                    Some(Data::String(s)) => Some(s.as_str()),
                    _ => None,
                },
                _ => None,
            };
            cache.retain(|((_, sid), _)| sid == session || app.tab(sid).is_some() || open_sid == Some(sid.as_str()));
        }
        cache.push(((key, session.to_owned()), entry));
    }
    value.map(|v| (ver, v))
}

/// The pills plugins put in the composer lane after the app's own (`SessionPluginPills`): their
/// dependency-memoized `show()` answer in the lane's capsule; a pill with `renderMenu` opens it as
/// a popover above, one without runs `run`. Unchanged frames enter zero JS VMs.
pub fn pill_views(app: &App, p: &Pal, session: &str) -> Vec<El> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let (mut vm_h, mut has_any) = (std::hash::DefaultHasher::new(), false);
    for (_, pl) in plugins.listed() {
        let c = pl.half.contribs.borrow();
        if !c.composer_pills.is_empty() {
            has_any = true;
            (pl.half.id.as_ref(), pl.half.adopted_vm.get(), c.composer_pills.len()).hash(&mut vm_h);
            for cp in &c.composer_pills {
                cp.key.hash(&mut vm_h);
            }
        }
    }
    let vms = if has_any { vm_h.finish().max(1) } else { 0 };
    if plugins.pill_vms.replace(vms) != vms {
        plugins.pill_answers.borrow_mut().retain(|((k, _), e)| {
            plugins.listed().any(|(_, pl)| {
                pl.half.adopted_vm.get() == e.vm && pl.half.contribs.borrow().composer_pills.iter().any(|cp| cp.key == *k)
            })
        });
        crate::plugin_host::services::timeline::invalidate_reader_cache();
    }
    if !has_any {
        return Vec::new();
    }
    let directory = app.session(session).map_or("", |s| s.directory.as_str());
    let mut out = Vec::new();
    for (i, pl) in plugins.listed() {
        let c = pl.half.contribs.borrow();
        let count = c.composer_pills.len();
        if count == 0 {
            continue;
        }
        // A pill's plugin starts at the next turn: at a launch that is just after the first frame
        // (`first_screen`), so the pill comes as soon as its plugin can answer.
        if !pl.running() {
            drop(c);
            dormant::want_now(app, &pl.manifest.id);
            continue;
        }
        let Some(script) = pl.adopted_script() else { continue };
        drop(c);
        for idx in 0..count {
            let Some(key) = pl.half.contribs.borrow().composer_pills.get(idx).map(|cp| cp.key) else { continue };
            let Some((ver, view)) = cached_composer_pill(app, pl, script, key, session, directory, || {
                pl.half.contribs.borrow().composer_pills.get(idx).and_then(|cp| cp.f("show").cloned())
            }) else {
                continue;
            };
            let (id, menu, run) = {
                let c = pl.half.contribs.borrow();
                let Some(cp) = c.composer_pills.get(idx) else { continue };
                (cp.spec.id.clone(), cp.f("renderMenu").is_some(), cp.f("run").cloned())
            };
            let anchor = format!("plugin-pill-{key}");
            let plugin = pl.half.id.clone();
            let open = plugins.overlay.pill_open(&plugin, &id);
            let inputs = ((p.theme, p.generation, p.dark), session_view::style::hover_none(), session, i, open, ver);
            out.push(rune::region_with(anchor.clone(), inputs, || {
                let name = view.title.clone().unwrap_or_else(|| view.label.clone());
                let ink = match view.tone {
                    Some(opencode_plugin_spec::Tone::Accent) => p.v2.icon_accent,
                    Some(t) => session_view::palette::token(p.dark, &format!("state-fg-{}", t.as_str())).unwrap_or(p.icon_muted),
                    None => p.icon_muted,
                };
                let mut pill = crate::subagents::chip(app, p, &anchor, name, open).shrink().min_w(0.0);
                // A leading icon sits 8 pt from the edge and 6 pt from its label, in a 16 pt box
                // (`composer-lane.css:62-66`, `plugin-pills.tsx`'s `PillIcon`).
                if let Some(icon) = &view.icon {
                    let glyph = rune::icon(crate::plugin_host::icons::resolve(&plugin, icon), 14.0).color(ink);
                    pill = pill.pl(8.0).gap(6.0).child(el().size(16.0, 16.0).center().child(glyph));
                }
                let sid = session.to_owned();
                pill.child(text(view.label).font(crate::view::UI).color(p.text).truncate().max_w(260.0).shrink().min_w(0.0))
                    .on_press_tx(move |s: &mut App, tx: &mut Tx| {
                        tx.instant();
                        let dir = s.session(&sid).map_or("", |info| info.directory.as_str()).to_owned();
                        let props = map([("sessionId", Data::String(sid.clone())), ("directory", Data::String(dir))]);
                        if menu {
                            if s.plugins.overlay.pill_open(&plugin, &id) {
                                return requests::close_popover(s, tx);
                            }
                            s.plugins.overlay = Overlay::PillMenu { plugin: plugin.clone(), id: id.clone(), anchor: anchor.clone(), data: props };
                            crate::popover::motion::opening(&s.diag.knobs, tx);
                        } else if let Some(run) = &run {
                            commands::spawn(s, i, run, std::slice::from_ref(&props), tx);
                        }
                    })
            }));
        }
    }
    out
}
