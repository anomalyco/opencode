//! Memoized titlebar items and composer pills: each plugin's dependency-memoized `show()` answer,
//! re-evaluated only when its VM, epoch, directory or a recorded `cx::Dep` moved.

use std::hash::{Hash, Hasher};

use rune::{El, Tx, col, row, text, el};
use rune_psychoscript::{Data, JsFn};

use super::{CachedView, hash_of};
use crate::App;
use crate::palette::Pal;
use crate::plugin_host::services::map;
use crate::plugin_host::ui::surfaces::stamp_surface_deps;
use crate::plugin_host::ui::{dep_stamps, titlebar_pill};
use crate::plugin_host::{Half, LiveVm, Overlay, Plugin, SurfaceScope, commands, cx, dormant, requests, runtime::engine, scope_epoch};

/// Hashes every listed plugin's adopted VM and `$items` keys into `plugins.$vms`; when that moves,
/// drops `$answers` entries whose VM or key went away. Evaluates to whether any plugin has `$items`.
/// Skips scanning while both `contrib::epoch()` and `Tracked::version(&app.plugins)` are unchanged
/// (`CONTRIB_EPOCH` starts at 1, so the default `(0, 0, 0)` always runs an initial scan). All live
/// mutations to `plugins.list`, `life`, `adopted_vm`, or `contribs` advance at least one gate;
/// `dispose_window_vm_impl` -> `Half::clear_stopped_vm` clears `adopted_vm`/`contribs` without
/// bumping either gate and is teardown-only (window disposal).
macro_rules! sync_answer_vms {
    ($app:expr, $plugins:expr, $items:ident, $vms:ident, $answers:ident, $key:pat, $k:ident) => {{
        let app = $app;
        let plugins = $plugins;
        let ep = crate::plugin_host::contrib::epoch();
        let pver = rune::Tracked::version(&app.plugins);
        let (cached_ep, cached_pver, prev_vms) = plugins.$vms.get();
        if cached_ep == ep && cached_pver == pver {
            prev_vms != 0
        } else {
            let (mut vm_h, mut has_any) = (std::hash::DefaultHasher::new(), false);
            for (_, pl) in plugins.listed() {
                let c = pl.half.contribs.borrow();
                if !c.$items.is_empty() {
                    has_any = true;
                    (pl.half.id.as_ref(), pl.half.adopted_vm.get(), c.$items.len()).hash(&mut vm_h);
                    for item in &c.$items {
                        item.key.hash(&mut vm_h);
                    }
                }
            }
            let vms = if has_any { vm_h.finish().max(1) } else { 0 };
            plugins.$vms.set((ep, pver, vms));
            if prev_vms != vms {
                plugins.$answers.borrow_mut().retain(|($key, e)| {
                    plugins.listed().any(|(_, pl)| {
                        pl.half.adopted_vm.get() == e.vm && pl.half.contribs.borrow().$items.iter().any(|item| item.key == *$k)
                    })
                });
                crate::plugin_host::services::timeline::invalidate_reader_cache();
                crate::plugin_host::services::composer_state::refresh_composer_text_observers(app);
            }
            has_any
        }
    }};
}

#[track_caller]
fn view_stamp(app: &App, half: &Half, script: &dyn LiveVm, scope_ep: u64, extra: u64, deps: &[cx::Dep]) -> u64 {
    let plugins = rune::Tracked::untracked(&app.plugins);
    hash_of(&(half.surface_version(Some(script)), scope_ep, extra, stamp_surface_deps(app, plugins, deps)))
}

/// Icon ink color for a composer pill or row's optional semantic `tone`.
pub(in crate::plugin_host::ui) fn pill_tone_ink(p: &Pal, tone: Option<opencode_plugin_spec::Tone>) -> rune::Color {
    match tone {
        Some(opencode_plugin_spec::Tone::Accent) => p.v2.icon_accent,
        Some(t) => session_view::palette::token(p.dark, &format!("state-fg-{}", t.as_str())).unwrap_or(p.icon_muted),
        None => p.icon_muted,
    }
}

/// Whether `entry` in `pill_answers` is still fresh for `pl`'s adopted VM on the active server and
/// `directory`, matching [`cached_composer_pill`]'s exact cache key.
pub(crate) fn composer_pill_fresh(
    app: &App,
    pl: &Plugin,
    directory: &str,
    entry: &CachedView<super::CachedPillView>,
) -> bool {
    let Some(script) = pl.adopted_script() else {
        return false;
    };
    let dir_h = hash_of(&(app.checkout.active_untracked().as_str(), directory));
    entry.vm == script.vm_id()
        && entry.version == view_stamp(app, &pl.half, script, scope_epoch(SurfaceScope::Composer), dir_h, &entry.deps)
}

/// Titlebar items: each plugin's dependency-memoized `show()` answer as a
/// [`titlebar_pill`](titlebar_pill), in the titlebar or, `vertical`, the sidebar's footer.
fn titlebar_pills(app: &App, p: &Pal, vertical: bool, always_only: bool) -> Vec<El> {
    // A check for updates someone asked for and closed the toast of runs on behind a pill drawn
    // here, natively, so the `updater` plugin's VM sleeps through it; a press opens the toast.
    let mut out: Vec<El> = (!always_only).then(|| crate::updater::progress_pill(app)).flatten()
        .map(|label| {
            let title = crate::updater::msg("pill.title", "Show update progress");
            let icon = (&titlebar_pill::DOWNLOAD).into();
            let pill = titlebar_pill::Pill { key: "updater.progress", label, title: Some(title), icon, busy: false, working: true, pressed: false, popover_backed: false, popover_open: false };
            titlebar_pill::view(app, p, vertical, pill, Some(crate::updater::progress_pill_pressed))
        })
        .into_iter()
        .collect();
    if !always_only && let Some(web) = crate::updater::web_update_pill(app) {
        let icon = (&titlebar_pill::DOWNLOAD).into();
        let pill = titlebar_pill::Pill {
            key: "updater.web",
            label: web.label,
            title: Some(web.title),
            icon,
            busy: web.busy,
            working: false,
            pressed: false,
            popover_backed: false,
            popover_open: false,
        };
        out.push(titlebar_pill::view(app, p, vertical, pill, Some(crate::updater::web_update_pill_pressed)));
    }
    if let Some(eng) = engine::ready(app) {
        (eng.live_titlebar_pills)(app, p, vertical, always_only, &mut out);
    } else {
        for (_, pl) in rune::Tracked::untracked(&app.plugins).listed() {
            let has_items = !pl.half.contribs.borrow().titlebar_items.is_empty();
            if has_items && (pl.manifest.id != "updater" || crate::updater::pending_version_untracked(app).is_some()) {
                dormant::want(app, &pl.manifest.id);
            }
        }
    }
    out
}

pub(in crate::plugin_host) fn live_titlebar_pills_impl(app: &App, p: &Pal, vertical: bool, always_only: bool, out: &mut Vec<El>) {
    let plugins = rune::Tracked::untracked(&app.plugins);
    if !sync_answer_vms!(app, plugins, titlebar_items, titlebar_vms, titlebar_answers, k, k) {
        return;
    }
    let open_pill = titlebar_pill::overlay_owner(plugins);
    for (i, pl) in plugins.listed() {
        let c = pl.half.contribs.borrow();
        let count = c.titlebar_items.len();
        if count == 0 {
            continue;
        }
        if !pl.running() {
            drop(c);
            if pl.manifest.id != "updater" || crate::updater::pending_version_untracked(app).is_some() {
                dormant::want(app, &pl.manifest.id);
            }
            continue;
        }
        let Some(script) = pl.adopted_script() else { continue };
        let vm = script.vm_id();
        drop(c);
        for idx in 0..count {
            let Some((key, always)) = pl.half.contribs.borrow().titlebar_items.get(idx).map(|t| (t.key, t.spec.always_in_titlebar == Some(true))) else { continue };
            if always_only && !always { continue; }
            if vertical && always { continue; }
            // One updater pill at a time: the progress pill stands in for Update while a ready
            // update's refresh stages a newer one.
            if key == "updater.update" && !out.is_empty() && crate::updater::progress_pill(app).is_some() {
                continue;
            }
            let hit = plugins
                .titlebar_answers
                .borrow()
                .iter()
                .find(|(k, e)| *k == key && e.vm == vm && e.version == view_stamp(app, &pl.half, script, scope_epoch(SurfaceScope::Titlebar), 0, &e.deps))
                .map(|(_, e)| (e.value.clone(), e.deps.iter().any(|d| matches!(d, cx::Dep::Popover(..)))));
            dep_stamps::lookup(hit.is_some());
            let (view, reads_popover) = match hit {
                Some(v) => v,
                None => {
                    let show = pl.half.contribs.borrow().titlebar_items.get(idx).and_then(|t| t.f("show").cloned());
                    let Some(show) = show else { continue };
                    let (raw, deps) = cx::recording(|| cx::enter(app, || engine::ready(app).and_then(|e| (e.eval_fn)(script, &show, &[]))));
                    let value: Option<opencode_plugin_spec::TitlebarItemView> = raw.and_then(|d| opencode_plugin_runtime::js::decode_data(&d).ok());
                    let reads_popover = deps.iter().any(|d| matches!(d, cx::Dep::Popover(..)));
                    let entry = CachedView { vm, version: view_stamp(app, &pl.half, script, scope_epoch(SurfaceScope::Titlebar), 0, &deps), deps, value: value.clone() };
                    let mut cache = plugins.titlebar_answers.borrow_mut();
                    if let Some(slot) = cache.iter_mut().find(|(k, _)| *k == key) {
                        slot.1 = entry;
                    } else {
                        cache.push((key, entry));
                    }
                    drop(cache);
                    crate::plugin_host::services::timeline::invalidate_reader_cache();
                    crate::plugin_host::services::composer_state::refresh_composer_text_observers(app);
                    (value, reads_popover)
                }
            };
            let Some(view) = view else { continue };
            let run = pl.half.contribs.borrow().titlebar_items.get(idx).and_then(|t| t.f("run").cloned());
            let icon = view
                .icon
                .as_deref()
                .map_or_else(|| (&titlebar_pill::DOWNLOAD).into(), |name| crate::plugin_host::icons::resolve(&pl.manifest.id, name));
            let pressed = view.pressed == Some(true);
            let popover_backed = open_pill == Some(key) || reads_popover || plugins.titlebar_popovers.contains(key);
            let popover_open = open_pill == Some(key) || (popover_backed && pressed);
            let pill = titlebar_pill::Pill { key, label: view.label, title: view.title, icon, busy: view.busy == Some(true), working: false, pressed, popover_backed, popover_open };
            let press = run.map(|run| move |s: &mut App, tx: &mut Tx| commands::spawn(s, i, &run, &[], tx));
            out.push(titlebar_pill::view(app, p, vertical, pill, press));
        }
    }
}

/// True when any running plugin contributes `titlebar.end` or a `TitlebarItem` with `alwaysInTitlebar`.
pub fn has_persistent_titlebar_items(app: &App) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    plugins.running().any(|(_, p)| {
        let c = p.half.contribs.borrow();
        c.slots.iter().any(|s| s.spec.at == opencode_plugin_spec::SlotName::TitlebarEnd)
            || c.titlebar_items.iter().any(|t| t.spec.always_in_titlebar == Some(true))
    })
}

/// Titlebar items at the trailing end of the horizontal titlebar row (`WindowTitlebar::trailing`),
/// including narrow windows regardless of tab layout (`shell.tsx:61`, `titlebar.tsx:1049-1053`).
/// In wide side tabs and the inbox, they belong in the sidebar's footer ([`sidebar_items`]).
pub fn titlebar_items(app: &App, p: &Pal) -> Option<El> {
    let chrome = crate::view::chrome();
    if chrome.row_h <= 0.0 {
        return None;
    }
    let horizontal = chrome.layout == crate::layout_state::TabLayout::Horizontal || chrome.narrow;
    let mut items = titlebar_pills(app, p, false, !horizontal);
    items.extend(super::titlebar_end_slots(app, p));
    if items.is_empty() {
        return None;
    }
    Some(row().key("plugin-titlebar-items").gap(6.0).center_y().no_window_drag().children(items))
}

/// The sidebar's footer of titlebar items, in side tabs and the inbox (`vertical-tabs-footer`):
/// 8 under the list, a column of pills.
pub fn sidebar_items(app: &App, p: &Pal) -> Option<El> {
    let items = titlebar_pills(app, p, true, false);
    (!items.is_empty()).then(|| col().key("vertical-tabs-footer").mt(8.0).w_full().items_start().children(items))
}

/// Borrowed lookup key passed across `PsychoscriptEngine::with_cached_composer_pill`.
#[derive(Clone, Copy)]
pub(crate) struct ComposerPillKey<'a> {
    key: &'static str,
    session: &'a str,
    directory: &'a str,
    capture_runs: bool,
}

#[allow(clippy::too_many_arguments)]
pub(in crate::plugin_host::ui) fn with_cached_composer_pill<R>(
    app: &App,
    pl: &Plugin,
    script: &dyn LiveVm,
    key: &'static str,
    session: &str,
    directory: &str,
    capture_runs: bool,
    get_show: impl FnOnce() -> Option<JsFn>,
    map_val: impl FnOnce(u64, &super::CachedPillView) -> R,
) -> Option<R> {
    let eng = engine::ready(app)?;
    let mut get_fn = Some(get_show);
    let mut map_fn = Some(map_val);
    let mut out = None;
    let lookup = ComposerPillKey { key, session, directory, capture_runs };
    (eng.with_cached_composer_pill)(
        app,
        pl,
        script,
        lookup,
        &mut || get_fn.take().and_then(|f| f()),
        &mut |ver: u64, view: &super::CachedPillView| {
            if let Some(f) = map_fn.take() {
                out = Some(f(ver, view));
            }
        },
    );
    out
}

pub(in crate::plugin_host) fn with_cached_composer_pill_impl(
    app: &App,
    pl: &Plugin,
    script: &dyn LiveVm,
    lookup: ComposerPillKey<'_>,
    get_show: &mut dyn FnMut() -> Option<JsFn>,
    map_val: &mut dyn FnMut(u64, &super::CachedPillView),
) {
    let key = lookup.key;
    let session = lookup.session;
    let directory = lookup.directory;
    let capture_runs = lookup.capture_runs;
    let plugins = rune::Tracked::untracked(&app.plugins);
    let vm = script.vm_id();
    let dir_h = hash_of(&(app.checkout.active_untracked().as_str(), directory));
    {
        let cache = plugins.pill_answers.borrow();
        if let Some((_, e)) = cache.iter().find(|((k, sid), e)| {
            *k == key && sid == session && e.vm == vm && e.version == view_stamp(app, &pl.half, script, scope_epoch(SurfaceScope::Composer), dir_h, &e.deps)
        }) {
            if let Some(v) = e.value.as_ref() {
                map_val(e.version, v);
            }
            drop(cache);
            dep_stamps::lookup(true);
            return;
        }
    }
    dep_stamps::lookup(false);
    let Some(show) = get_show() else {
        return;
    };
    let public_sid = if session.starts_with("draft:") { "" } else { session };
    let (raw, deps) = cx::recording(|| {
        cx::enter(app, || engine::ready(app).and_then(|e| (e.eval_composer_pill)(script, &show, public_sid, directory, capture_runs)))
    });
    let value = raw.map(|(view, row_runs)| super::CachedPillView { view, row_runs });
    let ver = view_stamp(app, &pl.half, script, scope_epoch(SurfaceScope::Composer), dir_h, &deps);
    if let Some(v) = value.as_ref() {
        map_val(ver, v);
    }
    let entry = CachedView { vm, version: ver, deps, value };
    crate::plugin_host::services::timeline::invalidate_reader_cache();
    let mut cache = plugins.pill_answers.borrow_mut();
    if let Some(slot) = cache.iter_mut().find(|((k, sid), _)| *k == key && sid == session) {
        slot.1 = entry;
    } else {
        if cache.len() > 32 {
            let open_sid = match &plugins.overlay {
                Overlay::PillMenu { scope, .. } => Some(scope.as_str()),
                _ => None,
            };
            cache.retain(|((_, sid), _)| sid == session || app.tab(sid).is_some() || open_sid == Some(sid.as_str()));
        }
        cache.push(((key, session.to_owned()), entry));
    }
    drop(cache);
    crate::plugin_host::services::composer_state::refresh_composer_text_observers(app);
}

/// Returns `(version, has_rows)` for composer pill `key` without cloning `CachedPillView`.
#[allow(clippy::too_many_arguments)]
fn cached_composer_pill_meta(
    app: &App,
    pl: &Plugin,
    script: &dyn LiveVm,
    key: &'static str,
    session: &str,
    directory: &str,
    capture_runs: bool,
    get_show: impl FnOnce() -> Option<JsFn>,
) -> Option<(u64, bool)> {
    with_cached_composer_pill(app, pl, script, key, session, directory, capture_runs, get_show, |ver, v| {
        (ver, v.view.rows.as_deref().is_some_and(|r| !r.is_empty()))
    })
}

/// Returns `(version, view)` for composer pill `key` on `(active server, session, directory)`,
/// running `show()` only when the plugin's `surface_version`, `epoch()`, active server,
/// `directory`, or a recorded `cx::Dep` moved.
#[allow(clippy::too_many_arguments)]
pub(in crate::plugin_host::ui) fn cached_composer_pill(
    app: &App,
    pl: &Plugin,
    script: &dyn LiveVm,
    key: &'static str,
    session: &str,
    directory: &str,
    capture_runs: bool,
    get_show: impl FnOnce() -> Option<JsFn>,
) -> Option<(u64, super::CachedPillView)> {
    with_cached_composer_pill(app, pl, script, key, session, directory, capture_runs, get_show, |ver, v| {
        (ver, v.clone())
    })
}

/// Schedules the next plugin poll to clear a stale `Overlay::PillMenu` spotted during a view pass.
pub(in crate::plugin_host::ui) fn request_pill_menu_reconcile(app: &App) {
    let plugins = rune::Tracked::untracked(&app.plugins);
    if !plugins.asked.replace(true) && let Some(wake) = rune::Tracked::untracked(&app.waker).as_ref() {
        wake();
    }
}

/// Route-aware composer scope key matching the currently displayed composer (`Route::Session`
/// uses the session id; `Route::Draft` prefixes `"draft:"` so it never aliases a real session id).
pub(in crate::plugin_host::ui) fn composer_scope_matches(app: &App, scope: &str) -> bool {
    match rune::Tracked::untracked(&app.route) {
        crate::Route::Session { id, .. } => scope == id.as_str(),
        crate::Route::Draft(id) => scope.strip_prefix("draft:") == Some(id.as_str()),
        _ => false,
    }
}

fn pill_menu_is_stale(app: &App) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let Overlay::PillMenu { plugin, id, scope, .. } = &plugins.overlay else {
        return false;
    };
    let Some((i, _)) = plugins.running().find(|(_, pl)| pl.half.id == *plugin) else {
        return true;
    };
    if !composer_scope_matches(app, scope) {
        return true;
    }
    let pl = &plugins.list[i];
    let pill = pl
        .half
        .contribs
        .borrow()
        .composer_pills
        .iter()
        .find(|c| c.spec.id == *id)
        .map(|c| (c.key, c.f("renderMenu").is_some(), c.f("show").cloned()));
    let Some((key, has_render_menu, show)) = pill else {
        return true;
    };
    let Some(script) = pl.adopted_script() else {
        return true;
    };
    let dir = app.composer_pill_directory(scope);
    let Some((_, has_rows)) = cached_composer_pill_meta(app, pl, script, key, scope, dir, !has_render_menu, || show) else {
        return true;
    };
    !has_render_menu && !has_rows
}

/// Closes `Overlay::PillMenu` when its owning plugin stopped, its pill disappeared, `show()`
/// returned nothing, or (without `renderMenu`) `rows` is missing or empty.
pub(in crate::plugin_host) fn reconcile_pill_menu(app: &mut App, tx: &mut Tx) -> bool {
    engine::ready(app).is_some_and(|e| (e.reconcile_pill_menu)(app, tx))
}

pub(in crate::plugin_host) fn reconcile_pill_menu_impl(app: &mut App, tx: &mut Tx) -> bool {
    if !pill_menu_is_stale(app) {
        return false;
    }
    requests::close_popover(app, tx);
    true
}

impl App {
    /// Server-aligned directory for `session`'s composer pills, without recording new `Tracked`
    /// reads on `source`, `route`, `checkout`, `sessions`, or `tabs`. Returns `""` while a live
    /// `Route::Session` targets a server other than the active checkout; otherwise returns the
    /// loaded session's non-empty directory or falls back to the matching active-server non-draft
    /// tab's non-empty directory.
    pub(crate) fn composer_pill_directory(&self, session: &str) -> &str {
        if let Some(draft_id) = session.strip_prefix("draft:") {
            return rune::Tracked::untracked(&self.tabs)
                .iter()
                .find(|t| t.is_draft() && t.id == draft_id)
                .map(|t| t.directory.as_str())
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| self.draft_dir());
        }
        let active_server = self.checkout.active_untracked();
        let live = matches!(rune::Tracked::untracked(&self.source), crate::Source::Live { .. });
        let on_active = !live
            || !matches!(
                rune::Tracked::untracked(&self.route),
                crate::Route::Session { server, .. }
                    if !crate::servers::runtime::same_peer_key(server, active_server)
            );
        if !on_active {
            return "";
        }
        self.session_untracked(session)
            .map(|s| s.directory.as_str())
            .filter(|d| !d.is_empty())
            .or_else(|| {
                rune::Tracked::untracked(&self.tabs)
                    .iter()
                    .find(|t| {
                        t.id == session
                            && crate::servers::runtime::same_peer_key(&t.server, active_server)
                    })
                    .map(|t| t.directory.as_str())
                    .filter(|d| !d.is_empty())
            })
            .unwrap_or("")
    }
}

/// Formats `"plugin-pill-{session}-{key}"` on the stack without allocating when `<= 128` bytes,
/// falling back to a single heap `String` for longer anchors.
#[inline]
fn with_pill_anchor<R>(session: &str, key: &str, f: impl FnOnce(&str) -> R) -> R {
    const HEAD: &str = "plugin-pill-";
    let len = HEAD.len() + session.len() + 1 + key.len();
    if len <= 128 {
        let mut buf = [0u8; 128];
        buf[..HEAD.len()].copy_from_slice(HEAD.as_bytes());
        let s_end = HEAD.len() + session.len();
        buf[HEAD.len()..s_end].copy_from_slice(session.as_bytes());
        buf[s_end] = b'-';
        buf[s_end + 1..len].copy_from_slice(key.as_bytes());
        if let Ok(anchor) = std::str::from_utf8(&buf[..len]) {
            return f(anchor);
        }
    }
    let mut owned = String::with_capacity(len);
    owned.push_str(HEAD);
    owned.push_str(session);
    owned.push('-');
    owned.push_str(key);
    f(&owned)
}

/// The pills plugins put above the draft composer on `Route::Draft`.
pub fn draft_pill_views(app: &App, p: &Pal, draft_id: &str) -> Vec<El> {
    let scope = format!("draft:{draft_id}");
    pill_views(app, p, &scope)
}

/// The pills plugins put in the composer lane after the app's own (`SessionPluginPills`): their
/// dependency-memoized `show()` answer in the lane's capsule; a pill with `renderMenu` (or
/// non-empty `rows`) opens it as a popover above, one without runs `run`. Unchanged frames enter
/// zero JS VMs.
pub fn pill_views(app: &App, p: &Pal, session: &str) -> Vec<El> {
    let Some(eng) = engine::ready(app) else {
        for (_, pl) in rune::Tracked::untracked(&app.plugins).listed() {
            let has_pills = !pl.half.contribs.borrow().composer_pills.is_empty();
            if has_pills
                && (pl.tier != crate::plugin_host::Tier::Bundled
                    || dormant::composer_pill_needs_wake(app, &pl.manifest.id, session, true))
            {
                dormant::want_now(app, &pl.manifest.id);
            }
        }
        return Vec::new();
    };
    (eng.live_composer_pills)(app, p, session)
}

pub(in crate::plugin_host) fn live_composer_pills_impl(app: &App, p: &Pal, session: &str) -> Vec<El> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    if !sync_answer_vms!(app, plugins, composer_pills, pill_vms, pill_answers, (k, _), k) {
        return Vec::new();
    }
    let directory = app.composer_pill_directory(session);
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
            if pl.tier != crate::plugin_host::Tier::Bundled
                || dormant::composer_pill_needs_wake(app, &pl.manifest.id, session, true)
            {
                dormant::want_now(app, &pl.manifest.id);
            }
            continue;
        }
        let Some(script) = pl.adopted_script() else { continue };
        drop(c);
        for idx in 0..count {
            let Some((key, render_menu)) = pl.half.contribs.borrow().composer_pills.get(idx).map(|cp| (cp.key, cp.f("renderMenu").is_some())) else { continue };
            let Some((ver, has_rows)) = cached_composer_pill_meta(app, pl, script, key, session, directory, !render_menu, || {
                pl.half.contribs.borrow().composer_pills.get(idx).and_then(|cp| cp.f("show").cloned())
            }) else {
                continue;
            };
            let menu = render_menu || has_rows;
            let built = with_pill_anchor(session, key, |anchor| {
                let c = pl.half.contribs.borrow();
                let Some(cp) = c.composer_pills.get(idx) else { return None };
                let open = matches!(
                    &plugins.overlay,
                    Overlay::PillMenu { plugin: pl_id, id: pill_id, anchor: a, .. }
                        if *pl_id == pl.half.id && pill_id == &cp.spec.id && a.as_str() == anchor
                );
                drop(c);
                let inputs = ((p.theme, p.generation, p.dark), session_view::style::hover_none(), session, i, open, render_menu, menu, ver);
                Some(rune::region_with(anchor, inputs, || {
                    let (label, title, icon, tone) = {
                        let cache = plugins.pill_answers.borrow();
                        let Some(view) = cache
                            .iter()
                            .find(|((k, sid), _)| *k == key && sid == session)
                            .and_then(|(_, e)| e.value.as_ref())
                            .map(|v| &v.view)
                        else {
                            return el();
                        };
                        (view.label.clone(), view.title.clone(), view.icon.clone(), view.tone)
                    };
                    let (id, run) = {
                        let c = pl.half.contribs.borrow();
                        let Some(cp) = c.composer_pills.get(idx) else { return el() };
                        (cp.spec.id.clone(), cp.f("run").cloned())
                    };
                    let plugin = pl.half.id.clone();
                    let anchor = anchor.to_owned();
                    let name = title.unwrap_or_else(|| label.clone());
                    let ink = pill_tone_ink(p, tone);
                    let mut pill = opencode_feature_subagents::chip_with_knobs_expanded(
                        &app.diag.knobs,
                        p,
                        &anchor,
                        name,
                        menu.then_some(open),
                    )
                    .shrink()
                    .min_w(0.0);
                    let popover_key = menu.then(|| {
                        if session.is_empty() {
                            ["plugin-pill-popover-", key].concat()
                        } else {
                            ["plugin-pill-popover-", session, "-", key].concat()
                        }
                    });
                    if let Some(popover_key) = &popover_key {
                        pill = pill.has_popup(if render_menu { rune::HasPopup::Dialog } else { rune::HasPopup::Menu });
                        if open {
                            pill = pill.controls(popover_key.as_str());
                        }
                    }
                    // A leading icon sits 8 pt from the edge and 6 pt from its label, in a 16 pt box
                    // (`composer-lane.css:62-66`, `plugin-pills.tsx`'s `PillIcon`).
                    if let Some(icon) = &icon {
                        let glyph = rune::icon(crate::plugin_host::icons::resolve(&plugin, icon), 14.0).color(ink);
                        pill = pill.pl(8.0).gap(6.0).child(el().size(16.0, 16.0).center().child(glyph));
                    }
                    let sid = session.to_owned();
                    pill.child(text(label).font(crate::view::UI).color(p.text).truncate().max_w(260.0).shrink().min_w(0.0))
                        .on_press(move |s: &mut App, tx: &mut Tx| {
                            tx.instant();
                            let dir = s.composer_pill_directory(&sid).to_owned();
                            // Never leak an internal `draft:<id>` scope as a real `sessionId` in SDK callbacks.
                            let public_sid = if sid.starts_with("draft:") { String::new() } else { sid.clone() };
                            let props = map([("sessionId", Data::String(public_sid)), ("directory", Data::String(dir))]);
                            if menu {
                                if matches!(
                                    &s.plugins.overlay,
                                    Overlay::PillMenu { plugin: pl_id, id: pill_id, anchor: a, .. }
                                        if *pl_id == plugin && pill_id == &id && a == &anchor
                                ) {
                                    return requests::close_popover(s, tx);
                                }
                                crate::pill_menu::dismiss(s);
                                s.plugins.overlay = Overlay::PillMenu { plugin: plugin.clone(), id: id.clone(), anchor: anchor.clone(), scope: sid.clone(), data: props };
                                if let Some(popover_key) = &popover_key {
                                    tx.focus(popover_key.as_str(), tx.focus_visible() || tx.by_keys());
                                }
                                crate::popover::motion::opening(&s.diag.knobs, tx);
                            } else if let Some(run) = &run {
                                commands::spawn(s, i, run, std::slice::from_ref(&props), tx);
                            }
                        })
                }))
            });
            if let Some(pill) = built {
                out.push(pill);
            }
        }
    }
    out
}
