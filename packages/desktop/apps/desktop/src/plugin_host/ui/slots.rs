//! Plugin shell slots rendered into Desktop chrome: `window.bottom`, `window.left`, `window.right`, `window.overlay`,
//! `session.header`, `session.location.menu`, `session.panel.*`, `home.main`,
//! `new-session.composer.after`, `session.message.footer`, `session.message.menu`,
//! `sidebar.section`, `sidebar.header`, and `sidebar.footer`, plus dependency-memoized `titlebar_items` and
//! `composer_pills`. Every slot goes through [`surfaces::render_opt_lazy`](super::surfaces::render_opt_lazy),
//! so idle frames enter zero JS VMs and construct zero `Data::Map` props on memo hits.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};

use opencode_plugin_spec::SlotName;
use opencode_ui::virtual_key::with_stack_key_parts;
use rune::{El, el};
use rune_psychoscript::{Data, JsFn};

use super::surfaces::{hash_dep_scoped, render_opt_lazy};
use crate::App;
use crate::palette::Pal;
use crate::plugin_host::services::map;
use crate::plugin_host::{SurfaceScope, cx, dormant, scope_epoch, slot_scope_epoch};
use crate::route::Route;

mod panel_slots;
pub(crate) mod pills;

pub use self::panel_slots::{
    composer_before_slots, composer_toolbar_slots, location_menu_slots, panel_end_slots,
    panel_end_slots_version, panel_new_list_slots, panel_new_slots, titlebar_end_slots,
};

pub use self::pills::{draft_pill_views, pill_views, sidebar_items, titlebar_items};
pub(crate) use self::pills::composer_pill_fresh;
pub(in crate::plugin_host) use self::pills::reconcile_pill_menu;
pub(super) use self::pills::{cached_composer_pill, pill_tone_ink, request_pill_menu_reconcile, with_cached_composer_pill};

/// Memoized decoded result of a reactive plugin `show()` callback (titlebar items, composer pills).
pub(crate) struct CachedView<T> {
    pub(crate) vm: Option<u64>,
    pub(crate) version: u64,
    pub(crate) deps: Vec<cx::Dep>,
    pub(crate) value: Option<T>,
}

pub(crate) type TitlebarAnswerCache = Vec<(&'static str, CachedView<opencode_plugin_spec::TitlebarItemView>)>;
/// Decoded `ComposerPillView` plus pinned `row.run` callbacks (empty when `renderMenu` is set).
#[derive(Clone)]
pub(crate) struct CachedPillView {
    pub(crate) view: opencode_plugin_spec::ComposerPillView,
    pub(crate) row_runs: Vec<Option<JsFn>>,
}

pub(crate) type PillAnswerCache = Vec<((&'static str, String), CachedView<CachedPillView>)>;

pub(super) type SlotHit = (usize, i64, Cow<'static, str>, Option<JsFn>);

pub(super) fn hash_of(v: &impl Hash) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

pub(super) fn hash_f64_bits(n: f64) -> u64 {
    (if n == 0.0 { 0.0 } else if n.is_nan() { f64::NAN } else { n }).to_bits()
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

#[inline]
fn with_slot_prefix<R>(at: SlotName, f: impl FnOnce(&str) -> R) -> R {
    const HEAD: &str = "slot:";
    let name = at.as_str();
    let len = HEAD.len() + name.len() + 1;
    if len <= 96 {
        let mut buf = [0u8; 96];
        buf[..HEAD.len()].copy_from_slice(HEAD.as_bytes());
        buf[HEAD.len()..HEAD.len() + name.len()].copy_from_slice(name.as_bytes());
        buf[HEAD.len() + name.len()] = b':';
        if let Ok(prefix) = std::str::from_utf8(&buf[..len]) {
            return f(prefix);
        }
    }
    let mut owned = String::with_capacity(len);
    owned.push_str(HEAD);
    owned.push_str(name);
    owned.push(':');
    f(&owned)
}

/// Scoped surface version for a single page-level slot (`home.main`, `new-session.composer.after`):
/// `0` when no listed plugin contributes `at`, matching `message_footer_version` with zero heap
/// prefix allocation.
pub(crate) fn slot_surfaces_version(app: &App, at: SlotName) -> u64 {
    if !has_slot(app, at) {
        return 0;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    with_slot_prefix(at, |prefix| {
        let mut h = std::hash::DefaultHasher::new();
        (slot_scope_epoch(at), opencode_i18n::locale().id(), *app.appearance_state.reduced_motion, super::tooltip::slot_version(app, prefix)).hash(&mut h);
        for (_, pl) in plugins.listed() {
            if !pl.half.contribs.borrow().slots.iter().any(|s| s.spec.at == at) { continue; }
            (pl.half.id.as_ref(), pl.running(), pl.half.adopted_vm.get(), pl.half.surface_version(pl.script())).hash(&mut h);
            for (key, deps) in pl.half.reads.borrow().iter().filter(|(k, _)| k.starts_with(prefix)) {
                key.hash(&mut h);
                for dep in deps { hash_dep_scoped(app, plugins, dep, &mut h); }
            }
        }
        h.finish().max(1)
    })
}

/// Scoped memo version for `session.message.footer` rows: `0` when no plugin registers that slot
/// (so finished timeline footers stay cached), otherwise hashes only the contributing plugins,
/// their recorded `slot:session.message.footer:*` `cx::Dep`s, `SurfaceScope::Session` epoch,
/// locale, reduced-motion state, and footer tooltips.
pub fn message_footer_version(app: &App) -> u64 {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let mut any = false;
    let mut h = std::hash::DefaultHasher::new();
    for (_, p) in plugins.listed() {
        if p.half.contribs.borrow().slots.iter().any(|s| s.spec.at == SlotName::SessionMessageFooter) {
            any = true;
            (p.half.id.as_ref(), p.running(), p.half.adopted_vm.get(), p.half.surface_version(p.script())).hash(&mut h);
            for (key, deps) in p.half.reads.borrow().iter().filter(|(k, _)| k.starts_with("slot:session.message.footer:")) {
                key.hash(&mut h);
                for dep in deps {
                    hash_dep_scoped(app, plugins, dep, &mut h);
                }
            }
        }
    }
    if !any {
        return 0;
    }
    (scope_epoch(SurfaceScope::Session), opencode_i18n::locale().id()).hash(&mut h);
    (*app.appearance_state.reduced_motion).hash(&mut h);
    super::tooltip::slot_version(app, "slot:session.message.footer:").hash(&mut h);
    h.finish().max(1)
}

pub(super) fn find_slots(app: &App, name: &str) -> Vec<SlotHit> {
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

/// [`find_slots`] for `name`, or `None` when no plugin contributes there.
pub(super) fn some_slots(app: &App, name: &str) -> Option<Vec<SlotHit>> {
    Some(find_slots(app, name)).filter(|found| !found.is_empty())
}

/// Renders `found` sorted by `(order, seq)`, passing each built slot through `wrap(plugin, id, el)`.
fn render_ordered_pairs(
    app: &App,
    p: &Pal,
    found: Vec<SlotHit>,
    surface_key: impl Fn(&str) -> String,
    props_hash: u64,
    build_props: impl Fn() -> Data,
    wrap: impl Fn(usize, &str, El) -> El,
) -> Vec<(i64, El)> {
    let mut all = found
        .into_iter()
        .enumerate()
        .filter_map(|(seq, (i, order, id, f))| {
            let key = surface_key(&id);
            let built = render_opt_lazy(app, p, i, &key, &f?, props_hash, &build_props)?;
            Some((order, seq, wrap(i, &id, built)))
        })
        .collect::<Vec<_>>();
    if all.len() > 1 {
        all.sort_unstable_by_key(|(order, seq, _)| (*order, *seq));
    }
    all.into_iter().map(|(order, _, built)| (order, built)).collect()
}

pub(super) fn render_ordered(
    app: &App,
    p: &Pal,
    found: Vec<SlotHit>,
    surface_key: impl Fn(&str) -> String,
    props_hash: u64,
    build_props: impl Fn() -> Data,
) -> Vec<El> {
    let pairs = render_ordered_pairs(app, p, found, surface_key, props_hash, build_props, |_, _, built| built);
    pairs.into_iter().map(|(_, built)| built).collect()
}

/// Renders slot `at` with the active `(server, directory)` context as its props.
fn context_slots(app: &App, p: &Pal, at: SlotName) -> Vec<El> {
    let name = at.as_str();
    let Some(found) = some_slots(app, name) else { return Vec::new() };
    let (server, dir) = active_context(app);
    let (srv, dir_ref) = (norm_opt_str(Some(server)), norm_opt_str(dir.as_deref()));
    let ph = hash_of(&(srv, dir_ref));
    render_ordered(app, p, found, |id| format!("slot:{name}:{id}"), ph, || {
        map([("server", opt_str(srv)), ("directory", opt_str(dir_ref))])
    })
}

pub(super) fn opt_str(v: Option<&str>) -> Data {
    v.filter(|s| !s.is_empty()).map_or(Data::Nil, |s| Data::String(s.to_owned()))
}

pub(super) fn norm_opt_str(v: Option<&str>) -> Option<&str> {
    v.filter(|s| !s.is_empty())
}

/// Active `(server, directory)` derived directly from the current route.
pub(super) fn active_context(app: &App) -> (&str, Option<Cow<'_, str>>) {
    match &*app.route {
        Route::Session { server: route_server, id } => {
            (route_server.as_str(), app.route_session_dir(route_server, id).map(Cow::Borrowed))
        }
        Route::Draft(id) => match app.tabs.iter().find(|t| t.is_draft() && t.id == *id) {
            Some(t) => (
                t.server.as_str(),
                (!t.directory.is_empty()).then_some(Cow::Borrowed(t.directory.as_str())),
            ),
            None => {
                let dir = app.composer_directory();
                (
                    crate::servers::runtime::active(app).as_str(),
                    (!dir.is_empty()).then_some(Cow::Owned(dir)),
                )
            }
        },
        Route::Home | Route::Automations => {
            let server = crate::servers::runtime::active(app).as_str();
            let dir = app.home_selected().map(|p| Cow::Borrowed(p.directory.as_str()));
            (server, dir)
        }
    }
}

/// What plugins put in session shell slot `name` (e.g. `session.header`): `active` for the
/// routed session, `compact` in a narrow header. Returns each rendered slot paired with its
/// declared `order` so native host triggers can interleave cleanly around third-party slots.
pub fn slot_with_orders(
    app: &App,
    p: &Pal,
    name: &str,
    session: &str,
    active: bool,
    compact: bool,
) -> Vec<(i64, El)> {
    let Some(found) = some_slots(app, name) else { return Vec::new() };
    let active_server = crate::servers::runtime::active(app);
    let on_active = !app.live()
        || !matches!(
            &*app.route,
            Route::Session { server, .. }
                if !crate::servers::runtime::same_peer_key(server, active_server)
        );
    let directory = if on_active {
        app.session_untracked(session).map_or("", |s| s.directory.as_str())
    } else {
        ""
    };
    let ph = hash_of(&(active_server.as_str(), session, directory, active, compact, true));
    let props = || {
        map([
            ("sessionId", Data::String(session.to_owned())),
            ("directory", Data::String(directory.to_owned())),
            ("active", Data::Bool(active)),
            ("compact", Data::Bool(compact)),
            ("shown", Data::Bool(true)),
        ])
    };
    render_ordered_pairs(app, p, found, |id| format!("slot:{name}:{id}:{session}"), ph, props, |_, _, built| built)
}

/// Plugins' `home.main` slot content on the Home view.
pub fn home_main_slots(app: &App, p: &Pal) -> Vec<El> {
    let Some(found) = some_slots(app, SlotName::HomeMain.as_str()) else { return Vec::new() };
    let server = norm_opt_str(Some(crate::servers::runtime::active(app).as_str()));
    let dir = norm_opt_str(app.home_selected().map(|proj| proj.directory.as_str()));
    let ph = hash_of(&(server, dir));
    render_ordered(app, p, found, |id| format!("slot:home.main:{id}"), ph, || {
        map([("server", opt_str(server)), ("directory", opt_str(dir))])
    })
}

/// Plugins' `new-session.composer.after` slot content directly below the draft composer.
pub fn draft_composer_after_slots(app: &App, p: &Pal) -> Vec<El> {
    context_slots(app, p, SlotName::NewSessionComposerAfter)
}

/// Plugins' `session.message.footer` slot content beneath an assistant turn in the timeline.
pub fn message_footer_slots(app: &App, p: &Pal, info: &session_view::timeline::MessageFooterInfo<'_>) -> Vec<El> {
    let Some(found) = some_slots(app, SlotName::SessionMessageFooter.as_str()) else { return Vec::new() };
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
    let (sid, mid) = (info.session_id, info.message_id);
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
    let Some(found) = some_slots(app, SlotName::SessionMessageMenu.as_str()) else { return Vec::new() };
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
    context_slots(app, p, SlotName::SidebarSection)
}

/// Plugins' `sidebar.header` compact action slot content in the left navigation sidebar header.
pub fn sidebar_header_slots(app: &App, p: &Pal) -> Vec<El> {
    context_slots(app, p, SlotName::SidebarHeader)
}

/// Plugins' `sidebar.footer` slot content below the session list in the left navigation sidebar.
pub fn sidebar_footer_slots(app: &App, p: &Pal) -> Vec<El> {
    context_slots(app, p, SlotName::SidebarFooter)
}

/// Plugins' `window.overlay` full-window overlays drawn below modals/lightboxes.
pub fn window_overlay_slots(app: &App, p: &Pal, dims: [f32; 2]) -> Vec<El> {
    crate::plugin_host::runtime::engine::ready(app).map_or_else(Vec::new, |e| (e.window_overlay_slots)(app, p, dims))
}

pub(in crate::plugin_host) fn window_overlay_slots_impl(app: &App, p: &Pal, dims: [f32; 2]) -> Vec<El> {
    let Some(found) = some_slots(app, SlotName::WindowOverlay.as_str()) else { return Vec::new() };
    let plugins = rune::Tracked::untracked(&app.plugins);
    let (server, dir) = active_context(app);
    let (srv, dir_ref, sid) = (norm_opt_str(Some(server)), norm_opt_str(dir.as_deref()), norm_opt_str(app.active_session_id()));
    let (w, h) = (f64::from(dims[0].max(0.0)), f64::from(dims[1].max(0.0)));
    let ph = hash_of(&(srv, dir_ref, sid, hash_f64_bits(w), hash_f64_bits(h)));
    let props = || map([
        ("server", opt_str(srv)),
        ("directory", opt_str(dir_ref)),
        ("sessionId", opt_str(sid)),
        ("width", Data::Number(w)),
        ("height", Data::Number(h)),
    ]);
    // Positioned full-window without `.hit()`, so pointer events pass through empty areas
    // to window chrome underneath unless the plugin's own child takes input.
    let layer = |i: usize, id: &str, built: El| {
        let plugin_id = plugins.list[i].manifest.id.as_str();
        with_stack_key_parts(&["plugin-window-overlay-", plugin_id, "-", id], |k| el().key(k))
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .child(built)
    };
    let pairs = render_ordered_pairs(app, p, found, |id| format!("slot:window.overlay:{id}"), ph, props, layer);
    pairs.into_iter().map(|(_, built)| built).collect()
}
