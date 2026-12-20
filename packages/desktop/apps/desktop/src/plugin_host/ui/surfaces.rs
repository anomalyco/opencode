//! Plugin contributions drawn into the app's surfaces: panels and their tab labels, shell slots,
//! titlebar items, composer pills, popovers, dialogs, Settings rows and pages, file viewers and
//! code blocks. Every render goes through [`render`], memoized on what it read; a render that
//! fails draws its error card (a shell slot draws nothing), and the rest of the shell carries on.

use std::hash::{Hash, Hasher};

use opencode_ui::virtual_key::{with_prefixed_key, with_stack_key_parts};
use rune::{El, Tx, col, el, row, text};
use rune_psychoscript::{Data, JsFn, LogLevel, Script};

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::plugin::{Contrib, Contribs};
use crate::plugin_host::services::{self, map};
use crate::plugin_host::{Life, LiveVm, console, cx, dormant, epoch, icons, reload_plugin, runtime::engine, surface_epoch_for_key};
use crate::view::UI_MED;

mod memo;

pub(crate) use self::memo::hash_data;
pub(crate) use super::slots::{PillAnswerCache, TitlebarAnswerCache};

thread_local! {
    /// A render logged an error since [`render`] cleared it.
    static FAILED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Active nesting depth of [`render_opt_lazy`] miss closures (gates nested `cx::read` forwarding).
    static RENDER_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Notes that the render running now failed (the scripts' log hook calls it on an error).
pub fn note_error() {
    FAILED.set(true);
}

/// Renders `f(view, props)` of plugin `i` as surface `surface`, entering the VM only when the
/// script ran, the props, the theme or what the render read last time changed. A shell slot
/// whose render fails draws nothing and isn't run again until the plugin reloads; the console
/// has the error. Other surfaces show the error card with Reload.
pub fn render(app: &App, p: &Pal, i: usize, surface: &str, f: &JsFn, props: Data) -> El {
    let mut h = std::hash::DefaultHasher::new();
    hash_data(&props, &mut h);
    render_opt_lazy(app, p, i, surface, f, h.finish(), move || props).unwrap_or_else(el)
}

/// Like [`render`], accepting a precomputed `props_hash` and building `Data` only on memo misses.
pub(super) fn render_lazy(app: &App, p: &Pal, i: usize, surface: &str, f: &JsFn, props_hash: u64, build_props: impl FnOnce() -> Data) -> El {
    render_opt_lazy(app, p, i, surface, f, props_hash, build_props).unwrap_or_else(el)
}

/// Zero-clone memo-hit render path: borrows `half.reads`, hashes `props_hash`, and defers
/// `build_props()`, DnD/tooltip/embed guards, and VM entry strictly into the memo-miss closure.
/// Returns `None` when a `slot:*` surface failed or returned `null`/`undefined`.
pub(super) fn render_opt_lazy(app: &App, p: &Pal, i: usize, surface: &str, f: &JsFn, props_hash: u64, build_props: impl FnOnce() -> Data) -> Option<El> {
    let eng = engine::ready(app)?;
    let mut once = Some(build_props);
    (eng.render_opt_lazy)(app, p, i, surface, f, props_hash, &mut || once.take().map_or(Data::Nil, |g| g()))
}

pub(in crate::plugin_host) fn render_opt_lazy_impl(app: &App, p: &Pal, i: usize, surface: &str, f: &JsFn, props_hash: u64, build_props: &mut dyn FnMut() -> Data) -> Option<El> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let plugin = &plugins.list[i];
    let vm = plugin.adopted_script()?;
    let script = engine::as_script(vm)?;
    let half = &plugin.half;
    let chrome = surface.starts_with("slot:");
    let settings_page = surface.starts_with("page:");
    let is_window = surface.starts_with("window:");
    if half.failed.borrow().contains(surface) {
        return settings_page.then(|| page_error_card(p, &plugin.manifest.id, &plugin.manifest.name, None));
    }
    plugins.dark.set(p.dark);
    let reduced_motion = *app.appearance_state.reduced_motion;
    let dep_stamp = {
        let reads = half.reads.borrow();
        let deps = reads.get(surface).map_or(&[][..], Vec::as_slice);
        (stamp_surface_deps(app, plugins, deps), settings_page.then(|| page_progress(app, deps)).flatten())
    };
    let mut h = std::hash::DefaultHasher::new();
    let settings_layout = settings_page.then(|| {
        (
            crate::settings::rows_wrap(),
            crate::settings::compact(),
            crate::settings::reveal_stamp_app(app),
        )
    });
    let panel_scale = (surface.starts_with("panel:") || surface.starts_with("file:"))
        .then(|| plugins.panel_scale.get().to_bits());
    let vm_id = f.vm_id();
    (
        (half.surface_version(Some(vm)), vm_id, surface_epoch_for_key(surface)),
        (p.theme, p.generation, p.dark, reduced_motion),
        (
            opencode_ui::scroller::device_scale().to_bits(),
            panel_scale,
            opencode_ui::style::touch_controls(),
            opencode_ui::style::hover_none(),
            settings_layout,
        ),
        props_hash,
    )
        .hash(&mut h);
    let lease = memo::begin(is_window, rune::Tracked::id(&app.plugins), vm_id, surface, &mut h, dep_stamp);
    let version = lease.version;
    enum Miss { Hit, Present, Absent, LoggedError, Errored }
    let (mut executed, mut outcome, mut read, mut in_live_pass, mut mutated_mid_render) = (false, Miss::Hit, Vec::new(), false, false);
    let mut run_miss = || {
        in_live_pass = lease.pass_matches();
        struct Restore(bool, u32);
        impl Drop for Restore { fn drop(&mut self) { FAILED.set(self.0); RENDER_DEPTH.set(self.1); } }
        let restore = Restore(FAILED.replace(false), RENDER_DEPTH.replace(RENDER_DEPTH.get() + 1));
        script.set_reduced_motion(reduced_motion);
        opencode_ui::odometer::set_reduced_motion(reduced_motion);
        let props = build_props();
        let before = script.metrics().renders;
        let props_for_bench = crate::flag("--plugin-bench").then(|| props.clone());
        let trace_on = crate::files::trace::on();
        let trace_args = trace_on.then(|| format!("{props:?}"));
        let t0 = trace_on.then(rune::time::Instant::now);
        let id = half.id.clone();
        let embed_guard = crate::plugin_host::native::embeds::begin_surface_render();
        let dnd_guard = super::dnd::begin_surface_render(surface);
        let _split_guard = super::split_pane::begin_surface_render();
        #[cfg(not(target_arch = "wasm32"))]
        let _browser_surface_guard = crate::surfaces::browser::view::begin_surface_render();
        let perf_spans = crate::shell::perf::active_span_handle(app);
        let perf_label = perf_spans.as_ref().map(|_| crate::shell::perf::spans::bundled_plugin_label(plugin.tier, &plugin.manifest.id));
        let (store_gen, ep, scope_ep, sig_ep, console_ver, shaders_ver) = (services::store::generation(), epoch(), surface_epoch_for_key(surface), crate::plugin_host::signal_epoch(), console::version(), services::shaders::version(app));
        let (res, rec) = crate::shell::perf::spans::record_opt(
            perf_spans.as_ref(), crate::shell::perf::spans::VIEW_PLUGIN_SURFACE, perf_label,
            || cx::recording(|| cx::rendering_surface(&id, surface, &props, || super::tooltip::with_surface(surface, || {
                cx::enter(app, || script.render_fn::<App>(surface, version, p.dark, f, std::slice::from_ref(&props)))
            }))),
        );
        let ran = script.metrics().renders > before;
        dnd_guard.finish(app, &id, surface, ran);
        embed_guard.finish(app, id, surface, ran);
        let logged_error = FAILED.get();
        drop(restore);
        let err_or_empty = || if settings_page { page_error_card(p, &plugin.manifest.id, &plugin.manifest.name, None) } else { el() };
        let built = match res {
            Ok(Some(node)) if !logged_error => { outcome = Miss::Present; node }
            Ok(None) if !logged_error => { outcome = Miss::Absent; el() }
            Ok(node) => { outcome = Miss::LoggedError; if chrome || settings_page { err_or_empty() } else { node.unwrap_or_else(el) } }
            Err(err) => {
                outcome = Miss::Errored;
                // Pre-flight errors (`failed`/stopped/stale `JsFn`/`with_ui(false)`) return `Err`
                // before the memo lookup without firing the script log hook (`FAILED`).
                if !logged_error { console::push(&half.id, LogLevel::Error, &err.message); }
                if chrome || settings_page { err_or_empty() } else { script.error_card::<App>(&err, p.dark) }
            }
        };
        if ran {
            executed = true;
            mutated_mid_render = services::store::generation() != store_gen || epoch() != ep || surface_epoch_for_key(surface) != scope_ep || crate::plugin_host::signal_epoch() != sig_ep || (console::version() != console_ver && rec.contains(&cx::Dep::Console)) || (services::shaders::version(app) != shaders_ver && rec.contains(&cx::Dep::Shaders));
            read = rec;
            if let (Some(t0), Some(args_str)) = (t0, trace_args) {
                crate::files::trace::plugin(&plugin.manifest.id, "render", surface, &args_str, t0.elapsed().as_micros() as u64);
            }
            if !matches!(outcome, Miss::Errored) { bench(app, p, script, surface, f, &props_for_bench); }
        }
        built
    };
    let built = if is_window { run_miss() } else {
        with_prefixed_key(script.memo_prefix(), surface, |k| {
            rune::memo::memo_with_hash(k, version, run_miss)
        })
    };
    super::dep_stamps::lookup(matches!(outcome, Miss::Hit));
    if matches!(outcome, Miss::LoggedError | Miss::Errored) {
        if chrome || settings_page {
            if in_live_pass { lease.remove(surface); }
            half.failed.borrow_mut().insert(surface.to_owned());
            if chrome { half.empty.borrow_mut().remove(surface); }
            return settings_page.then_some(built);
        }
        if in_live_pass { lease.store_if_missed(surface, dep_stamp); }
    }
    if chrome && matches!(outcome, Miss::Absent | Miss::Present) {
        let mut empty = half.empty.borrow_mut();
        if matches!(outcome, Miss::Absent) { empty.insert(surface.to_owned()); } else { empty.remove(surface); }
    }
    if executed {
        // Subscribe the enclosing `region_with` to non-PluginHost `Tracked` deps on Frame 1
        // (outside `memo_with_hash`'s `Tracked::Paused`) and rekey when the render did not mutate.
        let dep_hash = stamp_surface_deps(app, plugins, &read);
        if in_live_pass && matches!(outcome, Miss::Present | Miss::Absent) {
            if mutated_mid_render {
                lease.store_if_missed(surface, dep_stamp);
            } else {
                lease.rekey(surface, dep_stamp, (dep_hash, settings_page.then(|| page_progress(app, &read)).flatten()));
            }
        }
        let mut reads = half.reads.borrow_mut();
        if matches!(outcome, Miss::Errored) {
            let entry = reads.entry(surface.to_owned()).or_default();
            for dep in read { if !entry.contains(&dep) { entry.push(dep); } }
        } else { reads.insert(surface.to_owned(), read); }
        drop(reads);
        services::timeline::invalidate_reader_cache();
        services::composer_state::refresh_composer_text_observers(app);
        plugins.renders.set(plugins.renders.get() + 1);
    } else if !matches!(outcome, Miss::Errored) {
        if in_live_pass && matches!(outcome, Miss::Present | Miss::Absent) { lease.store_if_missed(surface, dep_stamp); }
        plugins.hits.set(plugins.hits.get() + 1);
    }
    // Nested renders (a file viewer inside `ui.codeView`) propagate reads to the enclosing surface.
    if RENDER_DEPTH.get() > 0 {
        half.reads.borrow().get(surface).into_iter().flatten().for_each(|dep| cx::read(dep.clone()));
        cx::read(cx::Dep::Plugin(half.id.clone()));
    }
    if chrome && half.empty.borrow().contains(surface) { None } else { Some(built) }
}

/// Hashes `dep` without registering `Tracked` reads on `app.plugins`, `app.composer`, or `UPDATER`.
/// All other deps run through `services::dep_version`, preserving region `Tracked` subscriptions
/// and accounting for every non-`Tracked` dep (`Console`, `Office`, `Perf`, `Contract`, `Browser`).
/// Opt-in [`super::dep_stamps`] measures it per caller (`#[track_caller]`).
#[track_caller]
#[inline]
pub(crate) fn hash_dep_scoped(app: &App, plugins: &crate::plugin_host::PluginHost, dep: &cx::Dep, h: &mut impl Hasher) {
    let _probe = super::dep_stamps::probe(dep);
    hash_dep_unprobed(app, plugins, dep, h);
}

/// [`hash_dep_scoped`]'s hashing, unchanged, without the measurement probe.
fn hash_dep_unprobed(app: &App, plugins: &crate::plugin_host::PluginHost, dep: &cx::Dep, h: &mut impl Hasher) {
    match dep {
        cx::Dep::Resource(plugin, path) => plugins.half(plugin).and_then(|half| half.resources.borrow().get(path).map(|r| r.ticket.generation())).hash(h),
        cx::Dep::Editor(plugin, index) => plugins.editors.borrow().version(plugin, *index).hash(h),
        cx::Dep::Popover(plugin, id) => plugins.overlay.popover_open(plugin, id).hash(h),
        cx::Dep::Flyout(plugin) => plugins.overlay.flyout_row(plugin).hash(h),
        cx::Dep::Dialog(plugin, id) => plugins.dialog.as_ref().is_some_and(|o| *o.plugin == **plugin && o.id == *id).hash(h),
        cx::Dep::AnyDialog => (plugins.dialog_open() || super::prompt_dialog::is_open(app) || crate::popup::modal_open_below_popup(app)).hash(h),
        cx::Dep::Server => {
            let active = app.checkout.active_untracked();
            let (is_live, is_local, allow_send) = match &*app.source {
                crate::Source::Live { server, allow_send, .. } => (true, server.is_local(), *allow_send),
                crate::Source::Fixture => (false, false, false),
            };
            let can_write = allow_send && app.fixture_run.stage.is_none();
            ((!active.is_sidecar()).then_some(active.as_str()), is_live, is_local, can_write).hash(h);
        }
        cx::Dep::Servers => {
            (crate::plugin_host::server_sources::version(), crate::servers::runtime::servers_semantic_digest(), crate::servers::health::version(), plugins.shared.facts.health_version).hash(h);
        }
        cx::Dep::Plugin(other) => plugins.list.iter().find(|q| q.half.id == *other).map(|q| q.half.surface_version(q.script())).hash(h),
        cx::Dep::Image(plugin, id) => plugins.shared.images.borrow().dep_stamp(plugin, *id).hash(h),
        cx::Dep::Video(plugin, url) => plugins.shared.videos.borrow().inline_failed(plugin, url).hash(h),
        cx::Dep::VideoHandle(plugin, id) => plugins.shared.videos.borrow().snapshot(plugin, *id).hash(h),
        cx::Dep::VideoControls(plugin, id) => plugins.shared.videos.borrow().controls_tick(plugin, *id).hash(h),
        cx::Dep::Dev(name) if name == "forceFocus" => plugins.force_focus.hash(h),
        cx::Dep::Updater => crate::updater::revision_untracked(app).hash(h),
        cx::Dep::TimelineActive => (services::timeline::active_version(), services::timeline::active_anchor_stamp(app)).hash(h),
        cx::Dep::ComposerFocus => {
            let edit = rune::Tracked::untracked(&app.composer);
            (app.has_composer(), app.settings_open(), edit.focused, edit.is_composing()).hash(h);
        }
        cx::Dep::ComposerText => rune::Tracked::untracked(&app.composer).text.hash(h),
        cx::Dep::Locale => opencode_i18n::locale().id().hash(h),
        other => services::dep_version(app, other).hash(h),
    }
}

/// A Settings page that reads the updater says how far a check someone waits on is (Settings ›
/// Updates): its stamp follows that progress too, which `Dep::Updater` elsewhere never does.
fn page_progress(app: &App, deps: &[cx::Dep]) -> Option<u64> {
    deps.iter().any(|d| matches!(d, cx::Dep::Updater)).then(|| crate::updater::progress_revision_untracked(app))
}

/// Computes a surface/callback dep stamp without subscribing callers to `Tracked<PluginHost>`.
/// Opt-in [`super::dep_stamps`] measures each dep per caller (`#[track_caller]`).
#[track_caller]
pub(crate) fn stamp_surface_deps(app: &App, plugins: &crate::plugin_host::PluginHost, deps: &[cx::Dep]) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    deps.len().hash(&mut h);
    for dep in deps {
        let _probe = super::dep_stamps::probe(dep);
        dep.hash(&mut h);
        match dep {
            cx::Dep::TimelineActive => services::timeline::active_message(app).hash(&mut h),
            _ => hash_dep_unprobed(app, plugins, dep, &mut h),
        }
    }
    h.finish()
}

/// `--plugin-bench`: the first three times a surface rebuilds (the first often runs before its
/// data arrives), runs its render 1,000 more times and prints the p50 and p99 time of one
/// rebuild (script and `El` construction): `rebuild`, every memo missing; `warm`, as a following
/// frame sees it, the surface missing and the script's own `view:Memo`s holding what didn't change.
fn bench(app: &App, p: &Pal, script: &Script, surface: &str, f: &JsFn, props: &Option<Data>) {
    thread_local! {
        static DONE: std::cell::RefCell<std::collections::HashMap<String, u32>> = std::cell::RefCell::default();
    }
    let Some(props) = props else { return };
    let key = surface.split(':').take(2).collect::<Vec<_>>().join(":");
    let nth = DONE.with_borrow_mut(|d| {
        let n = d.entry(key).or_default();
        *n += 1;
        *n
    });
    if nth > 3 {
        return;
    }
    let id = format!("bench:{surface}");
    for (name, seed, warm) in [("rebuild", 0x5eed_0000u64, false), ("warm", 0x3eed_0000, true)] {
        let mut times = Vec::with_capacity(1000);
        for n in 0..1000u64 {
            let start = rune::time::Instant::now();
            let run = || cx::enter(app, || script.render_fn::<App>(&id, n ^ seed, p.dark, f, std::slice::from_ref(props)));
            let built = if warm { rune::memo::as_next_build(run) } else { run() };
            let us = start.elapsed().as_secs_f64() * 1e6;
            match built {
                Ok(node) => { drop(node); times.push(us); }
                Err(err) => { eprintln!("plugin bench: {} {surface}: {name}#{nth} error: {}", script.name(), err.message); return; }
            }
        }
        times.sort_by(f64::total_cmp);
        eprintln!("plugin bench: {} {surface}: {name}#{nth} p50 {:.1} us p99 {:.1} us max {:.1} us (n 1000)", script.name(), times[499], times[989], times[999]);
    }
}
/// Each running plugin's contributions of one kind, with the plugin's index.
pub(super) fn each<'a, S: 'a, R>(app: &'a App, pick: impl Fn(&Contribs) -> Vec<R> + 'a) -> Vec<(usize, R)> {
    let _ = std::marker::PhantomData::<S>;
    rune::Tracked::untracked(&app.plugins)
        .listed()
        .flat_map(|(i, p)| pick(&p.half.contribs.borrow()).into_iter().map(move |r| (i, r)))
        .collect()
}

/// Asks each dormant plugin among `found` (from [`each`]) to start: `now` at the next turn, for
/// a surface that shows it, else in idle time. A dormant plugin's entries have no functions, so the
/// surface draws without them meanwhile.
pub(super) fn want_asleep<R>(app: &App, found: &[(usize, R)], now: bool) {
    let plugins = rune::Tracked::untracked(&app.plugins);
    for (i, _) in found {
        let p = &plugins.list[*i];
        if !p.running() {
            if now { dormant::want_now(app, &p.manifest.id) } else { dormant::want(app, &p.manifest.id) }
        }
    }
}

/// What a render needs from a contribution: its key, a function and its spec's fields.
fn take<S: Clone>(list: &[Contrib<S>], f: &str) -> Vec<(&'static str, S, Option<JsFn>)> {
    list.iter().map(|c| (c.key, c.spec.clone(), c.f(f).cloned())).collect()
}

// ---- Slots, titlebar, composer -----------------------------------------------------------------

pub use super::slots::{
    draft_composer_after_slots, has_running_slot, has_slot, home_main_slots,
    message_footer_slots, message_footer_version, message_menu_slots, pill_views,
    sidebar_footer_slots, sidebar_header_slots, sidebar_items, sidebar_section_slots,
    slot_with_orders, titlebar_items, window_overlay_slots,
};

#[allow(clippy::too_many_arguments)]
pub(in crate::plugin_host) fn with_composer_pill_view<R>(
    app: &App, pl: &crate::plugin_host::Plugin, script: &dyn LiveVm, key: &'static str, session: &str, directory: &str, capture_runs: bool,
    get_show: impl FnOnce() -> Option<JsFn>, f: impl FnOnce(&opencode_plugin_spec::ComposerPillView) -> R,
) -> Option<R> {
    super::slots::with_cached_composer_pill(app, pl, script, key, session, directory, capture_runs, get_show, |_, v| f(&v.view))
}

pub(crate) fn session_composer_pills_semantic_hash(app: &App, session: &str, pill_tip_ver: u64) -> u64 {
    crate::plugin_host::scopes::session_composer_pills_semantic_hash(app, session, pill_tip_ver)
}
pub(crate) use super::window_slots::WINDOW_SLOT_REGIONS;
pub use super::window_slots::{WindowSlotRender, invalidate_perf_window_slots, window_slot};

// ---- Popovers and dialogs ----------------------------------------------------------------------

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub use super::overlays::dialog_card;
pub use super::overlays::{dialog_view_in, popover_view};

/// A server source's entry `rec` (key `key`), as its window half's `row` draws it in
/// Settings › Servers, with its latest health check.
pub fn server_row(app: &App, p: &Pal, key: &str, rec: &crate::plugin_host::ServerRec) -> Option<El> {
    let plugin = key.split_once(':')?.0;
    let Some((i, f)) = rune::Tracked::untracked(&app.plugins).running().find_map(|(i, pl)| {
        (pl.manifest.id == plugin).then(|| pl.half.contribs.borrow().server_sources.iter().find(|c| c.spec.id == rec.source).and_then(|c| c.f("row").cloned())).flatten().map(|f| (i, f))
    }) else {
        if with_stack_key_parts(&[plugin, ".", &rec.source], |k| crate::plugin_host::dormant::recorded_fn(app, plugin, "server_sources", k, "row")) {
            crate::plugin_host::dormant::want_now(app, plugin);
        }
        return None;
    };
    let health = crate::servers::health::get(&opencode_kit::servers::ServerKey::new(key));
    let mut h = std::hash::DefaultHasher::new();
    (rec.id.as_str(), key).hash(&mut h);
    hash_health(health.as_ref(), &mut h);
    Some(with_prefixed_key("server:", key, |surf| {
        render_lazy(app, p, i, surf, &f, h.finish(), || {
            map([("id", Data::String(rec.id.clone())), ("key", Data::String(key.to_owned())), ("health", health_data(health.as_ref()))])
        })
    }))
}

fn hash_health(health: Option<&opencode_servers::health::Health>, h: &mut impl Hasher) {
    use opencode_servers::health::{Health, ProbeResult};
    match health {
        Some(Health::Probe(ProbeResult::Healthy { version, .. })) => (0u8, version.as_deref()).hash(h),
        Some(Health::Checking { managed: true }) => 1u8.hash(h),
        Some(Health::Probe(ProbeResult::Unreachable | ProbeResult::Unauthorized)) => 2u8.hash(h),
        Some(Health::Incompatible) => 3u8.hash(h),
        _ => 4u8.hash(h),
    }
}

/// A server's health as plugins read it (`ServerHealth`, `toPluginHealth`): it has no stages,
/// so a server that isn't ready, or not checked yet, has none.
pub fn health_data(health: Option<&opencode_servers::health::Health>) -> Data {
    use opencode_servers::health::{Health, ProbeResult};
    match health {
        Some(Health::Probe(ProbeResult::Healthy { version, .. })) => map([("healthy", Data::Bool(true)), ("version", version.clone().map_or(Data::Nil, Data::String))]),
        Some(Health::Checking { managed: true }) => map([("healthy", Data::Bool(false)), ("checking", Data::Bool(true))]),
        Some(Health::Probe(ProbeResult::Unreachable | ProbeResult::Unauthorized)) => map([("healthy", Data::Bool(false))]),
        Some(Health::Incompatible) => map([("healthy", Data::Bool(false)), ("incompatible", Data::Bool(true))]),
        _ => Data::Nil,
    }
}

/// A server source's cover over tab `tab` of its entry `rec` (key `key`), which isn't ready
/// (`PluginServerCover`): its window half's `cover`, filling the tab's area. None when the
/// source draws none.
pub fn server_cover(app: &App, p: &Pal, key: &str, rec: &crate::plugin_host::ServerRec, tab: &str) -> Option<El> {
    let plugin = key.split_once(':')?.0;
    let plugins = rune::Tracked::untracked(&app.plugins);
    let Some((i, f)) = plugins.running().find_map(|(i, pl)| {
        (pl.manifest.id == plugin).then(|| pl.half.contribs.borrow().server_sources.iter().find(|c| c.spec.id == rec.source).and_then(|c| c.f("cover").cloned())).flatten().map(|f| (i, f))
    }) else {
        if with_stack_key_parts(&[plugin, ".", &rec.source], |k| crate::plugin_host::dormant::recorded_fn(app, plugin, "server_sources", k, "cover")) {
            crate::plugin_host::dormant::want_now(app, plugin);
            // Keep the tab covered with the same base fill while the dormant window VM wakes on
            // the next available host turn, preventing a flash of the disconnected tab underneath.
            return Some(with_prefixed_key("plugin-server-cover-", key, |k| col().key(k)).fill(p.bg_base).on_press(|_: &mut App| {}));
        }
        return None;
    };
    let visit = plugins.cover_visit.visit();
    let dialog = crate::plugin_host::servers::dialog_shows(app);
    let mut h = std::hash::DefaultHasher::new();
    (rec.id.as_str(), key, tab, visit, dialog).hash(&mut h);
    let body = with_prefixed_key("cover:", key, |surf| {
        render_lazy(app, p, i, surf, &f, h.finish(), || {
            map([
                ("id", Data::String(rec.id.clone())),
                ("key", Data::String(key.to_owned())),
                ("tab", Data::String(tab.to_owned())),
                ("visit", Data::Integer(visit)),
                ("dialog", Data::Bool(dialog)),
            ])
        })
    });
    // Sized by the edges `view` pins it to (the main area under the titlebar), not the window's.
    Some(with_prefixed_key("plugin-server-cover-", key, |k| col().key(k)).fill(p.bg_base).on_press(|_: &mut App| {}).child(body))
}

// ---- Settings ----------------------------------------------------------------------------------

/// Settings › Plugins rows a plugin added (`AddSetting`), as `(key, title, description, control)`.
pub fn setting_rows(app: &App, p: &Pal, i: usize) -> Vec<(String, String, String, El)> {
    let plugin = &rune::Tracked::untracked(&app.plugins).list[i];
    let rows: Vec<_> = plugin.half.contribs.borrow().settings.iter().map(|c| (c.spec.clone(), c.f("render").cloned())).collect();
    rows.into_iter()
        .map(|(spec, f)| {
            let control = f.map_or_else(el, |f| with_prefixed_key("setting:", &spec.id, |surf| render(app, p, i, surf, &f, Data::Nil)));
            let mut row_key = String::with_capacity(8 + plugin.manifest.id.len() + spec.id.len());
            row_key.push_str("plugin-");
            row_key.push_str(&plugin.manifest.id);
            row_key.push('-');
            row_key.push_str(&spec.id);
            (row_key, spec.title, spec.description.unwrap_or_default(), control)
        })
        .collect()
}

/// The settings pages plugins add: on host page `page` as sections, or as pages of their own
/// (`page` None), by key.
fn page_specs(app: &App, page: Option<&str>) -> Vec<(usize, &'static str, opencode_plugin_spec::SettingsPageSpec, Option<JsFn>)> {
    each::<(), _>(app, |c| c.settings_pages.iter().map(|s| (s.key, s.spec.clone(), s.f("render").cloned())).collect())
        .into_iter()
        .filter(|(_, (_, spec, _))| spec.page.map(|p| p.as_str()) == page)
        .map(|(i, (key, spec, f))| (i, key, spec, f))
        .collect()
}

/// What page `spec` of plugin `i` draws at the end of its header, when it draws anything.
fn page_actions(app: &App, p: &Pal, i: usize, spec: &opencode_plugin_spec::SettingsPageSpec) -> Option<El> {
    let f = rune::Tracked::untracked(&app.plugins).list[i].half.contribs.borrow().settings_pages.iter().find(|c| c.spec.id == spec.id).and_then(|c| c.f("renderActions").cloned())?;
    Some(with_prefixed_key("page-actions:", &spec.id, |surf| render(app, p, i, surf, &f, Data::Nil)))
}

fn page_body(app: &App, p: &Pal, i: usize, spec: &opencode_plugin_spec::SettingsPageSpec, f: &JsFn) -> El {
    let target = crate::settings::revealed_target_app(app);
    let mut h = std::hash::DefaultHasher::new();
    target.hash(&mut h);
    with_prefixed_key("page:", &spec.id, |surf| {
        render_lazy(app, p, i, surf, f, h.finish(), || {
            map([("target", target.map_or(Data::Nil, |t| Data::String(t.to_owned())))])
        })
    })
}

/// Whether plugin `plugin_id` is currently running and contributing a live `SettingsPage` on host
/// page `page` (such as `"updater"` on `"general"`).
pub fn has_live_settings_section(app: &App, plugin_id: &str, page: &str) -> bool {
    rune::Tracked::untracked(&app.plugins).running().any(|(_, p)| {
        p.manifest.id == plugin_id
            && p.half.contribs.borrow().settings_pages.iter().any(|s| {
                s.spec.page.map(|hp| hp.as_str()) == Some(page) && s.f("render").is_some()
            })
    })
}

/// The settings pages plugins add on host page `page` (`general`, `servers`), as sections of
/// that page (`PluginSettingsSections`). A section draws its own title and list
/// (`ui.settingsList`), as Desktop's do. Each contributed section sits in its own `region_with`
/// keyed strictly on that plugin's surface version and recorded deps so one plugin's update
/// rebuilds only its own card.
pub fn settings_pages(app: &App, p: &Pal, page: &str) -> Vec<El> {
    let found = page_specs(app, Some(page));
    let indices: Vec<(usize, ())> = found.iter().map(|(i, ..)| (*i, ())).collect();
    want_asleep(app, &indices, true);
    let plugins = rune::Tracked::untracked(&app.plugins);
    let reduced_motion = *app.appearance_state.reduced_motion;
    let scale_bits = opencode_ui::scroller::device_scale().to_bits();
    let pointer = (opencode_ui::style::touch_controls(), opencode_ui::style::hover_none());
    let layout = (crate::settings::rows_wrap(), crate::settings::compact());
    let pal_key = (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp());
    let locale = opencode_i18n::locale().id();
    let target = crate::settings::revealed_target_app(app);
    let reveal = crate::settings::reveal_stamp_app(app);
    found
        .into_iter()
        .filter_map(|(i, key, spec, f)| {
            let f = f?;
            let plugin = &plugins.list[i];
            let half = &plugin.half;
            let (dep_stamp, failed, tooltip_ver) = with_prefixed_key("page:", &spec.id, |surf| {
                let reads = half.reads.borrow();
                let deps = reads.get(surf).map_or(&[][..], Vec::as_slice);
                let dep = (stamp_surface_deps(app, plugins, deps), page_progress(app, deps));
                let failed = half.failed.borrow().contains(surf);
                let tip = super::tooltip::slot_version_any(app, &[surf]);
                (dep, failed, tip)
            });
            let inputs = (
                (half.surface_version(plugin.adopted_script()), f.vm_id(), epoch(), failed),
                (dep_stamp, tooltip_ver),
                (pal_key, reduced_motion, scale_bits, pointer),
                (locale, layout, target, reveal),
            );
            Some(with_prefixed_key("plugin-page-", key, |region_key| {
                rune::region_with(region_key, inputs, || {
                    col().key(region_key).w_full().child(page_body(app, p, i, &spec, &f))
                })
            }))
        })
        .collect()
}

/// The plugins' own Settings pages, in order, by key, each with whether it belongs beside
/// Experimental and About (`group: "about"`).
pub fn settings_page_ids(app: &App) -> Vec<(String, bool)> {
    page_specs(app, None).into_iter().map(|(_, key, spec, _)| (key.to_owned(), spec.about == Some(true))).collect()
}

fn own_page(app: &App, key: &str) -> Option<(usize, &'static str, opencode_plugin_spec::SettingsPageSpec, Option<JsFn>)> {
    page_specs(app, None).into_iter().find(|(_, k, spec, _)| *k == key || spec.id == key)
}

/// The key of the plugin page a manifest's search entry names by its id.
pub fn settings_page_key(app: &App, id: &str) -> String {
    own_page(app, id).map_or_else(|| id.to_owned(), |(_, key, _, _)| key.to_owned())
}

pub fn settings_page_title(app: &App, key: &str) -> Option<String> {
    own_page(app, key).map(|(_, _, spec, _)| spec.title)
}

/// The controls a plugin's page draws at the end of its header (`renderActions`).
pub fn settings_page_actions(app: &App, p: &Pal, key: &str) -> Option<El> {
    let (i, _, spec, _) = own_page(app, key)?;
    page_actions(app, p, i, &spec)
}

/// A plugin page's rail icon: one of the plugin's own (`icons/<name>.svg`) or a host icon by name.
pub fn settings_page_icon(app: &App, key: &str) -> Option<rune::IconSource> {
    own_page(app, key).and_then(|(i, _, spec, _)| Some(icons::resolve(&rune::Tracked::untracked(&app.plugins).list[i].manifest.id, &spec.icon?)))
}

/// Error card with Reload shown when a plugin Settings page fails to render or its plugin errored.
fn page_error_card(p: &Pal, id: &str, name: &str, why: Option<&str>) -> El {
    let plugin_id = id.to_owned();
    let title = opencode_i18n::t!("rune.plugins.settingsError.title", name = name);
    let desc = why
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| opencode_i18n::t!("rune.plugins.settingsError.description").to_owned());
    let btn =
        with_prefixed_key("plugin-page-reload-", id, |k| row().key(k))
        .role("button")
        .label(opencode_i18n::t!("rune.plugins.reload"))
        .h(28.0)
        .px(10.0)
        .center()
        .radius(6.0)
        .border(0.5, p.border)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(move |app: &mut App, tx: &mut Tx| {
            tx.instant();
            if dormant::wake(app, &plugin_id, dormant::Why::Use) {
                return;
            }
            if let Some(idx) = app.plugins.find(&plugin_id) {
                app.plugins.list[idx].half.failed.borrow_mut().clear();
                reload_plugin(app, idx);
            }
        })
        .child(text(opencode_i18n::t!("rune.plugins.reload")).font(UI_MED).color(p.text));
    crate::settings::settings_card(
        p,
        &format!("plugin-page-error-{id}"),
        std::iter::once((format!("plugin-page-error-row-{id}"), title.as_str(), desc, btn)),
    )
}

/// A plugin page: its title, description and what it draws.
pub fn settings_page(app: &App, p: &Pal, key: &str) -> Option<(String, String, El)> {
    let (i, _, spec, f) = own_page(app, key)?;
    let body = match f.as_ref() {
        Some(f) => page_body(app, p, i, &spec, f),
        None => {
            let plugin = &rune::Tracked::untracked(&app.plugins).list[i];
            if matches!(plugin.life, Life::Errored { .. }) {
                page_error_card(p, &plugin.manifest.id, &plugin.manifest.name, plugin.life.why())
            } else {
                want_asleep(app, &[(i, ())], true);
                el()
            }
        }
    };
    Some((spec.title.clone(), spec.description.clone().unwrap_or_default(), body))
}

// ---- Files and code blocks ---------------------------------------------------------------------

thread_local! {
    /// The host's own view of the code block a plugin renders now, for `ui.genUi` to place.
    static NATIVE: std::cell::RefCell<Option<El>> = const { std::cell::RefCell::new(None) };
}

/// Takes the host's view of the block being rendered (`ui.genUi`); None outside a code block.
pub fn take_native() -> Option<El> {
    NATIVE.take()
}

/// The running plugin and code block that render ```` ```language ```` blocks.
fn code_block_of(app: &App, language: &str) -> Option<(usize, opencode_plugin_spec::CodeBlockSpec, Option<JsFn>)> {
    let found: Vec<_> = each::<(), _>(app, |c| c.code_blocks.iter().map(|c| (c.spec.clone(), c.f("render").cloned())).collect())
        .into_iter()
        .filter(|(_, (spec, _))| spec.languages.iter().any(|l| l.eq_ignore_ascii_case(language)))
        .collect();
    want_asleep(app, &found, true);
    let plugins = rune::Tracked::untracked(&app.plugins);
    if found.is_empty() && !plugins.boot.later().is_empty() {
        for f in plugins.boot.later() {
            let id = f.manifest.id.as_str();
            let matches = f.tier != crate::plugin_host::Tier::Bundled
                || (crate::plugin_host::sources::contributions(id).contains(&"CodeBlock")
                    && crate::plugin_host::sources::code_languages(id)
                        .is_none_or(|langs| langs.iter().any(|l| l.eq_ignore_ascii_case(language))));
            if matches {
                dormant::want_now(app, id);
            }
        }
    }
    found.into_iter().find(|(i, _)| plugins.list[*i].running()).map(|(i, (spec, f))| (i, spec, f))
}

pub fn code_block_lang(app: &App, language: &str) -> bool {
    code_block_of(app, language).is_some()
}

/// A plugin's view of one ```` ```language ```` block (`CodeBlock.render`), `native` the host's
/// own view of it, which `ui.genUi` places; `version` moves whenever `native` does.
#[allow(clippy::too_many_arguments)]
pub fn code_block(app: &App, p: &Pal, language: &str, key: &str, code: &str, streaming: bool, version: u64, native: El) -> Option<El> {
    let Some((i, spec, Some(f))) = code_block_of(app, language) else { return Some(native) };
    let sid = app.active_session_id();
    let mut ph = std::hash::DefaultHasher::new();
    (code, language, sid, streaming, version).hash(&mut ph);
    struct RestoreNative(Option<El>);
    impl Drop for RestoreNative { fn drop(&mut self) { NATIVE.set(self.0.take()); } }
    let _restore_native = RestoreNative(NATIVE.replace(Some(native)));
    let sid_str = sid.unwrap_or_default();
    let built = with_stack_key_parts(&["code:", &spec.id, ":", sid_str, ":", key], |surf| {
        render_lazy(app, p, i, surf, &f, ph.finish(), || {
            map([
                ("code", Data::String(code.to_owned())),
                ("language", Data::String(language.to_ascii_lowercase())),
                ("sessionId", sid.map_or(Data::Nil, |s| Data::String(s.to_owned()))),
                ("streaming", Data::Bool(streaming)),
                ("revision", Data::Integer(version as i64)),
            ])
        })
    });
    Some(built)
}

fn record_matches_ext(rec: &dormant::Record, ext: &str) -> bool {
    let Some(viewers) = rec.window.get("file_viewers").filter(|es| !es.is_empty()) else {
        return false;
    };
    viewers.iter().any(|entry| {
        let Some(exts) = entry
            .spec
            .get("extensions")
            .and_then(serde_json::Value::as_array)
            .filter(|a| !a.is_empty())
        else {
            return true;
        };
        exts.iter().any(|v| {
            v.as_str()
                .map(|s| s.trim_start_matches('.'))
                .filter(|s| !s.is_empty())
                .is_none_or(|wanted| wanted.eq_ignore_ascii_case(ext))
        })
    })
}

/// A plugin's view of file `path`, when a file viewer takes its extension.
pub fn file_viewer(app: &App, p: &Pal, session: &str, directory: &str, path: &str) -> Option<El> {
    let ext = std::path::Path::new(path).extension()?.to_string_lossy().to_ascii_lowercase();
    let found: Vec<_> = each::<(), _>(app, |c| take(&c.file_viewers, "render")).into_iter().filter(|(_, (_, s, _))| s.extensions.iter().any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&ext))).collect();
    want_asleep(app, &found, true);
    let plugins = rune::Tracked::untracked(&app.plugins);
    if found.is_empty() && !plugins.boot.later().is_empty() {
        for f in plugins.boot.later() {
            let id = f.manifest.id.as_str();
            let matches = f.tier != crate::plugin_host::Tier::Bundled
                || (crate::plugin_host::sources::contributions(id).contains(&"FileViewer")
                    && crate::plugin_host::sources::files_hash(id, &f.origin, f.tier)
                        .and_then(|h| plugins.dormant.kept(id, &h))
                        .is_none_or(|rec| record_matches_ext(rec, &ext)));
            if matches {
                dormant::want_now(app, id);
            }
        }
    }
    let (i, (key, spec, f)) = found.into_iter().find(|(i, _)| plugins.list[*i].running())?;
    let f = f?;
    let abs_parts: [&str; 3] = if opencode_kit::path::is_absolute(path) {
        [path, "", ""]
    } else {
        [directory.trim_end_matches(['/', '\\']), "/", path]
    };
    let body = with_stack_key_parts(&abs_parts, |abs| {
        let mut h = std::hash::DefaultHasher::new();
        (abs, session, directory).hash(&mut h);
        with_stack_key_parts(&["file:", &spec.id, ":", session, ":", abs], |surf| {
            render_lazy(app, p, i, surf, &f, h.finish(), || {
                map([
                    ("path", Data::String(abs.to_owned())),
                    ("sessionId", Data::String(session.to_owned())),
                    ("directory", Data::String(directory.to_owned())),
                ])
            })
        })
    });
    // `artifact-view.tsx:168`: a `flex min-h-0 flex-1 flex-col` container so the viewer owns its
    // scrollport, pinned zoom controls and centred placeholders (`office-scroll`, `office-workbook`).
    Some(with_prefixed_key("plugin-file-", key, |k| col().key(k)).w_full().grow(1.0).min_h(0.0).child(body))
}
