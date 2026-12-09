//! Plugin contributions drawn into the app's surfaces: panels and their tab labels, shell slots,
//! titlebar items, composer pills, popovers, dialogs, Settings rows and pages, file viewers and
//! code blocks. Every render goes through [`render`], memoized on what it read; a render that
//! fails draws its error card (a shell slot draws nothing), and the rest of the shell carries on.

use std::hash::{Hash, Hasher};

use rune::{El, Tx, col, el, row, text};
use rune_psychoscript::{Data, JsFn, LogLevel, Script};
use session_view::palette::Elevate as _;

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::plugin::{Contrib, Contribs};
use crate::plugin_host::services::{self, map};
use crate::plugin_host::{Flyout, FlyoutEvent, Life, OpenDialog, Overlay, console, cx, dormant, epoch, icons, reload, requests};
use crate::view::UI_MED;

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
pub(super) fn render_opt_lazy(
    app: &App,
    p: &Pal,
    i: usize,
    surface: &str,
    f: &JsFn,
    props_hash: u64,
    build_props: impl FnOnce() -> Data,
) -> Option<El> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let plugin = &plugins.list[i];
    let script = plugin.adopted_script()?;
    let half = &plugin.half;
    let chrome = surface.starts_with("slot:");
    let settings_page = surface.starts_with("page:");
    if half.failed.borrow().contains(surface) {
        return settings_page.then(|| page_error_card(p, &plugin.manifest.id, &plugin.manifest.name, None));
    }
    plugins.dark.set(p.dark);
    let reduced_motion = *app.appearance_state.reduced_motion;
    let dep_stamp = {
        let reads = half.reads.borrow();
        reads.get(surface).map_or_else(|| stamp_surface_deps(app, plugins, &[]), |deps| stamp_surface_deps(app, plugins, deps))
    };
    let mut h = std::hash::DefaultHasher::new();
    (half.surface_version(Some(script)), f.vm_id(), epoch(), p.theme, p.generation, p.dark, reduced_motion, dep_stamp, props_hash).hash(&mut h);
    let version = h.finish();
    enum Miss { Hit, Present, Absent, LoggedError, Errored }
    let (mut executed, mut outcome, mut read) = (false, Miss::Hit, Vec::new());
    let run_miss = || {
        struct Restore(bool, u32);
        impl Drop for Restore { fn drop(&mut self) { FAILED.set(self.0); RENDER_DEPTH.set(self.1); } }
        let restore = Restore(FAILED.replace(false), RENDER_DEPTH.replace(RENDER_DEPTH.get() + 1));
        script.set_reduced_motion(reduced_motion);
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
        let perf_spans = crate::shell::perf::active_span_handle(app);
        let perf_label = perf_spans.as_ref().map(|_| crate::shell::perf::spans::bundled_plugin_label(plugin.tier, &plugin.manifest.id));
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
            read = rec;
            if let (Some(t0), Some(args_str)) = (t0, trace_args) {
                crate::files::trace::plugin(&plugin.manifest.id, "render", surface, &args_str, t0.elapsed().as_micros() as u64);
            }
            if !matches!(outcome, Miss::Errored) { bench(app, p, script, surface, f, &props_for_bench); }
        }
        built
    };
    let built = if surface.starts_with("window:") { run_miss() } else {
        let mut memo_key = String::with_capacity(script.memo_prefix().len() + surface.len());
        memo_key.push_str(script.memo_prefix());
        memo_key.push_str(surface);
        rune::memo::memo_with_hash(memo_key, version, run_miss)
    };
    if matches!(outcome, Miss::LoggedError | Miss::Errored) && (chrome || settings_page) {
        half.failed.borrow_mut().insert(surface.to_owned());
        if chrome { half.empty.borrow_mut().remove(surface); }
        return settings_page.then_some(built);
    }
    if chrome && matches!(outcome, Miss::Absent | Miss::Present) {
        let mut empty = half.empty.borrow_mut();
        if matches!(outcome, Miss::Absent) { empty.insert(surface.to_owned()); } else { empty.remove(surface); }
    }
    if executed {
        // Subscribe the enclosing `region_with` to non-PluginHost `Tracked` deps on Frame 1
        // (outside `memo_with_hash`'s `Tracked::Paused`).
        if !read.is_empty() { let _ = stamp_surface_deps(app, plugins, &read); }
        let mut reads = half.reads.borrow_mut();
        if matches!(outcome, Miss::Errored) {
            let entry = reads.entry(surface.to_owned()).or_default();
            for dep in read { if !entry.contains(&dep) { entry.push(dep); } }
        } else { reads.insert(surface.to_owned(), read); }
        drop(reads);
        services::timeline::invalidate_reader_cache();
        plugins.renders.set(plugins.renders.get() + 1);
    } else if !matches!(outcome, Miss::Errored) { plugins.hits.set(plugins.hits.get() + 1); }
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
pub(crate) fn hash_dep_scoped(app: &App, plugins: &crate::plugin_host::PluginHost, dep: &cx::Dep, h: &mut impl Hasher) {
    match dep {
        cx::Dep::Resource(plugin, path) => plugins.half(plugin).and_then(|half| half.resources.borrow().get(path).map(|r| r.ticket.generation())).hash(h),
        cx::Dep::Editor(plugin, index) => {
            let mut eh = std::hash::DefaultHasher::new();
            plugins.editors.borrow().iter().find(|((p, idx), _)| p.as_str() == plugin.as_ref() && *idx == *index).map(|(_, e)| e).hash(&mut eh);
            (eh.finish() >> 11).hash(h);
        }
        cx::Dep::Popover(plugin, id) => plugins.overlay.popover_open(plugin, id).hash(h),
        cx::Dep::Flyout(plugin) => plugins.overlay.flyout_row(plugin).hash(h),
        cx::Dep::Dialog(plugin, id) => plugins.dialog.as_ref().is_some_and(|o| *o.plugin == **plugin && o.id == *id).hash(h),
        cx::Dep::AnyDialog => (plugins.dialog_open() || super::prompt_dialog::is_open(app) || crate::popup::modal_open_below_popup(app)).hash(h),
        cx::Dep::Servers => {
            (crate::plugin_host::server_sources::version(), crate::servers::version(), crate::servers::runtime::version(), crate::servers::health::version(), plugins.shared.facts.health_version).hash(h);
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

/// Computes a surface/callback dep stamp without subscribing callers to `Tracked<PluginHost>`.
pub(crate) fn stamp_surface_deps(app: &App, plugins: &crate::plugin_host::PluginHost, deps: &[cx::Dep]) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    for dep in deps {
        match dep {
            cx::Dep::TimelineActive => services::timeline::active_message(app).hash(&mut h),
            _ => hash_dep_scoped(app, plugins, dep, &mut h),
        }
    }
    h.finish()
}

/// Zero-allocation structural hash of a `Data` payload (replaces `format!("{props:?}")`).
pub(crate) fn hash_data(d: &Data, h: &mut impl Hasher) {
    match d {
        Data::Nil => 0u8.hash(h),
        Data::Bool(b) => (1u8, b).hash(h),
        Data::Integer(i) => (2u8, i).hash(h),
        Data::Number(n) => {
            let bits = if *n == 0.0 {
                0.0f64.to_bits()
            } else if n.is_nan() {
                f64::NAN.to_bits()
            } else {
                n.to_bits()
            };
            (3u8, bits).hash(h);
        }
        Data::String(s) => (4u8, s).hash(h),
        Data::Bytes(b) => (5u8, b).hash(h),
        Data::List(items) => {
            (6u8, items.len()).hash(h);
            for item in items {
                hash_data(item, h);
            }
        }
        Data::Map(fields) => {
            (7u8, fields.len()).hash(h);
            for (k, v) in fields {
                k.hash(h);
                hash_data(v, h);
            }
        }
    }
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
    sidebar_header_slots, sidebar_items, sidebar_section_slots, slot_with, titlebar_items,
    window_overlay_slots,
};
pub(crate) use super::window_slots::WINDOW_SLOT_REGIONS;
pub use super::window_slots::{WindowSlotRender, invalidate_perf_window_slots, window_slot};

// ---- Popovers and dialogs ----------------------------------------------------------------------

/// The open plugin popover and the scrim under it that closes it.
pub fn popover_view(app: &App, p: &Pal) -> Vec<El> {
    let (plugin, id, data) = match &app.plugins.overlay {
        Overlay::Closed => return Vec::new(),
        Overlay::Popover { plugin, id, data, .. } | Overlay::PillMenu { plugin, id, data, .. } => (plugin, id, data),
    };
    let Some((i, _)) = app.plugins.running().find(|(_, pl)| pl.half.id == *plugin) else { return Vec::new() };
    let half = &app.plugins.list[i].half;
    let scrim = crate::popover::scrim::<App>("plugin-popover-scrim", requests::close_popover)
        .press_focuses_below()
        .on_secondary_press(|s: &mut App, _: rune::PointerPress, tx: &mut Tx| requests::close_popover(s, tx));
    let scrim = if crate::popup::PRESS_ON_DOWN { scrim.press_on_down() } else { scrim };
    if let Overlay::PillMenu { anchor, .. } = &app.plugins.overlay {
        let menu_sid = match data {
            Data::Map(m) => match m.get("sessionId") {
                Some(Data::String(s)) => Some(s.as_str()),
                _ => None,
            },
            _ => None,
        };
        if menu_sid.is_some() && menu_sid != app.active_session_id() {
            return Vec::new();
        }
        let pill = half.contribs.borrow().composer_pills.iter().find(|c| c.spec.id == *id).map(|c| (c.key, c.f("renderMenu").cloned(), c.f("show").cloned()));
        let Some((key, Some(menu), show)) = pill else { return Vec::new() };
        let pl = &app.plugins.list[i];
        let sid = menu_sid.unwrap_or("");
        let fallback_dir = match data {
            Data::Map(m) => match m.get("directory") { Some(Data::String(s)) => s.as_str(), _ => "" },
            _ => "",
        };
        let dir = app.session(sid).map_or(fallback_dir, |s| s.directory.as_str());
        let view = pl.adopted_script().and_then(|s| super::slots::cached_composer_pill(app, pl, s, key, sid, dir, || show)).map(|(_, v)| v);
        let Some(view) = view else { return Vec::new() };
        let content = render(app, p, i, &format!("pill:{id}"), &menu, data.clone());
        // The host keeps only the frame: everything inside, any heading included, is the
        // plugin's, and the view's title (else its label) names it (`plugin-pills.tsx`).
        let name = view.title.unwrap_or(view.label);
        let card = col()
            .key(if sid.is_empty() { format!("plugin-pill-popover-{key}") } else { format!("plugin-pill-popover-{sid}-{key}") })
            .role("dialog")
            .label(name)
            .w(320.0)
            // `w-80 p-1` inside a 0.5 transparent border (`[data-composer-pill-panel]`).
            .padding(4.5)
            .radius(10.0)
            .fill(p.layer1)
            .elevate(p.floating)
            .on_press(|_: &mut App| {})
            .child(content);
        return wrap_popover_modal(app, vec![scrim, crate::popover::place(&app.diag.knobs, card, anchor, rune::Side::Top, rune::Align::Start, 8.0)]);
    }
    let Overlay::Popover { anchor, side, align, gap, flyout, .. } = &app.plugins.overlay else { return Vec::new() };
    let found = half.contribs.borrow().popovers.iter().find(|c| c.spec.id == *id).map(|c| (c.key, c.f("render").cloned()));
    let Some((key, Some(f))) = found else { return Vec::new() };
    let content = render(app, p, i, &format!("popover:{id}"), &f, map([("data", data.clone())]));
    let mut content = col().key(format!("plugin-popover-{key}")).on_press(|_: &mut App| {}).child(content);
    if key == "browser.site" {
        content = content.motion(rune::Spring::NONE).instant_changes();
    }
    let mut out = vec![scrim, crate::popover::place(&app.diag.knobs, content, anchor, *side, *align, *gap)];
    out.extend(flyout_view(app, p, i, flyout));
    wrap_popover_modal(app, out)
}

/// Portals an imperative plugin popover into `POPOVERS` under a raised modal scope when another
/// Rune modal sits beneath `PLUGIN_TOP` and no `CHROME_POPUP` menu is open above the dialog,
/// preserving paint order, active-modal hit filtering, and `EscapeBand::POPOVER` dismissal order.
fn wrap_popover_modal(app: &App, out: Vec<El>) -> Vec<El> {
    if !crate::popup::modal_open_below_popup(app) || app.popup.is_open() {
        return out;
    }
    let modal = el().key("plugin-popover-modal").role("none")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .transition(rune::Transition::none())
        .escape_band(rune::EscapeBand::POPOVER)
        .modal_tx(false, requests::close_popover)
        .children(out)
        .raise();
    vec![el().key("plugin-popover-portal").role("none").absolute(0.0, 0.0).portal(crate::overlays::target::POPOVERS, modal)]
}

/// The list a popover row opened, hung beside its row (drawn after the popover that holds the
/// row): its top 2 above the row's, so its first row lines up with it across the list's 2 inset
/// (`session-service-flyout`, `translateY(row - 2)`), 2 out from the row, which sits 2 inside
/// the card, so it meets the card's edge.
fn flyout_view(app: &App, p: &Pal, i: usize, flyout: &Flyout) -> Option<El> {
    let list = flyout.list()?;
    let half = &app.plugins.list[i].half;
    let (key, f) = half.contribs.borrow().popovers.iter().find(|c| c.spec.id == list.id).map(|c| (c.key, c.f("render").cloned()))?;
    let content = render(app, p, i, &format!("flyout:{}", list.id), &f?, map([("data", list.data.clone())]));
    // An anchored element keeps its anchor's top whatever its margin, so the list moves up inside it.
    let body = col()
        .mt(-2.0)
        // Where the list is, for the rows' safe triangle; drawing doesn't depend on it.
        .on_layout_tx(|s: &mut App, rect, tx: &mut Tx| {
            s.plugins.aim.list.set(Some(rect));
            tx.live_only();
        })
        // The pointer reached the list: the aim ends (`aim.cancelled`).
        .on_hover_change(|s: &mut App, inside: bool, tx: &mut Tx| {
            let aiming = matches!(&s.plugins.overlay, Overlay::Popover { flyout, .. } if matches!(**flyout, Flyout::Aiming { .. }));
            if !(inside && aiming) {
                return tx.live_only();
            }
            requests::step_flyout(s, None, FlyoutEvent::Settled, tx);
        })
        .child(content);
    Some(col().key(format!("plugin-flyout-{key}")).anchored(list.row.clone(), list.side, rune::Align::Start, 2.0).on_press(|_: &mut App| {}).child(body))
}

/// The open plugin dialog's card sized for `win`, without its modal scrim or focus trap (for
/// standalone story stages as well as [`dialog_view`]).
pub fn dialog_card(app: &App, p: &Pal, win: [f32; 2]) -> Option<(&'static str, El)> {
    dialog_card_at(app, p, win).map(|(key, card, _)| (key, card))
}

/// [`dialog_card`], and the top edge the card keeps when it's one that only grows downward (a
/// tall one: `dialog.css:163-170`).
fn dialog_card_at(app: &App, p: &Pal, win: [f32; 2]) -> Option<(&'static str, El, Option<f32>)> {
    use crate::widgets::{DialogSize, Fit};
    let open = app.plugins.dialog.as_ref()?;
    let (i, _) = app.plugins.running().find(|(_, pl)| pl.half.id == open.plugin)?;
    let found = app.plugins.list[i].half.contribs.borrow().dialogs.iter().find(|c| c.spec.id == open.id).map(|c| (c.key, c.spec.clone(), c.f("render").cloned()));
    let (key, spec, Some(f)) = found? else { return None };
    let size = match spec.size {
        Some(opencode_plugin_spec::DialogSize::Tall) => DialogSize::Tall,
        Some(opencode_plugin_spec::DialogSize::Large) => DialogSize::Large,
        Some(opencode_plugin_spec::DialogSize::XLarge) => DialogSize::XLarge,
        Some(opencode_plugin_spec::DialogSize::Fullscreen) => DialogSize::Fullscreen,
        _ => DialogSize::Normal,
    };
    // A tall one is `<Dialog size="tall" fit>` (`site-chooser.tsx:356`): as tall as its content up
    // to its size's height, on bg-base like the larger ones (`dialog.css:172-176`).
    let (fit, default_radius, fill) = match size {
        DialogSize::Normal => (Fit::Content, 6.0, p.layer1),
        DialogSize::Tall => (Fit::Content, 12.0, p.bg_base),
        DialogSize::Large | DialogSize::XLarge | DialogSize::Fullscreen => (Fit::Fixed, 12.0, p.bg_base),
    };
    let radius = spec.radius.map_or(default_radius, |r| r as f32);
    let content = render(app, p, i, &format!("dialog:{}", open.id), &f, map([("data", open.data.clone())]));
    // The clip goes on a child: on the card it would clip the card's own shadow too.
    // A normal one's content scrolls past its height, as `DialogBody`'s `overflow-y-auto` box does
    // in `runtime/plugin/ui.tsx`; a large one's fills it.
    let inner = col().w_full().clip_rounded(radius);
    let inner = if fit == Fit::Fixed {
        inner.h_full().child(content)
    } else if size == DialogSize::Tall {
        // Its body doesn't scroll as a whole: at the size's height, what in it may shrink (its
        // list) gives way and scrolls by itself (`site-chooser.tsx:375-378`, `min-h-0`).
        inner.shrink().min_h(0.0).child(content)
    } else if spec.hide_scrollbar == Some(true) {
        inner.shrink().min_h(0.0).child(session_view::scroller::scroller(format!("plugin-dialog-scroll-{key}")).hidden(col().w_full().shrink().min_h(0.0), content))
    } else {
        inner.shrink().min_h(0.0).child(session_view::scroller::scroller(format!("plugin-dialog-scroll-{key}")).build::<App>(p, col().w_full().shrink().min_h(0.0), content))
    };
    let card = col()
        .key(format!("plugin-dialog-{key}"))
        .role("dialog")
        .label(spec.title.clone().unwrap_or_default())
        .radius(radius)
        .fill(fill)
        .elevate(p.overlay)
        .transition(rune::Transition::none())
        .child(inner);
    let card = crate::widgets::sized(card, size, fit, win);
    Some((key, card, (size == DialogSize::Tall).then(|| size.top(win[1]))))
}

/// Which modal overlay layer the currently open plugin dialog belongs to (defaulting to
/// `DialogLayer::Elevated` when omitted on `DialogSpec`).
pub fn dialog_layer(app: &App) -> Option<opencode_plugin_spec::DialogLayer> {
    let open = app.plugins.dialog.as_ref()?;
    let (i, _) = app.plugins.running().find(|(_, pl)| pl.half.id == open.plugin)?;
    let layer = app.plugins.list[i]
        .half
        .contribs
        .borrow()
        .dialogs
        .iter()
        .find(|c| c.spec.id == open.id)?
        .spec
        .layer
        .unwrap_or(opencode_plugin_spec::DialogLayer::Elevated);
    Some(layer)
}

/// The open plugin dialog over a scrim, as the app's own dialogs sit: in Desktop's dialog frame
/// at the plugin's size preset (`runtime/plugin/ui.tsx` `Dialog`): a normal one as tall as its
/// content (`<Dialog fit>`), a tall one as tall as its content up to its size's height with its top
/// edge kept, a large or x-large one its size's height, each of those on bg-base with 12 pt corners.
/// Esc or a press outside closes it and runs its `onDismiss`.
pub fn dialog_view(app: &App, p: &Pal, cx: &rune::Cx<App>) -> Vec<El> {
    let Some((key, card, top)) = dialog_card_at(app, p, crate::widgets::dialog_window(cx, *app.zoom)) else { return Vec::new() };
    let card = card.modal_tx(true, requests::dismiss_dialog);
    crate::widgets::modal(&format!("plugin-dialog-modal-{key}"), p, card, top)
}

/// Renders the open plugin dialog only when its declared [`opencode_plugin_spec::DialogLayer`]
/// matches `target`.
pub fn dialog_view_in(app: &App, p: &Pal, cx: &rune::Cx<App>, target: opencode_plugin_spec::DialogLayer) -> Vec<El> {
    if dialog_layer(app) != Some(target) {
        return Vec::new();
    }
    dialog_view(app, p, cx)
}

/// A server source's entry `rec` (key `key`), as its window half's `row` draws it in
/// Settings › Servers, with its latest health check.
pub fn server_row(app: &App, p: &Pal, key: &str, rec: &crate::plugin_host::ServerRec) -> Option<El> {
    let plugin = key.split_once(':')?.0;
    let Some((i, f)) = app.plugins.running().find_map(|(i, pl)| {
        (pl.manifest.id == plugin).then(|| pl.half.contribs.borrow().server_sources.iter().find(|c| c.spec.id == rec.source).and_then(|c| c.f("row").cloned())).flatten().map(|f| (i, f))
    }) else {
        if crate::plugin_host::dormant::recorded_fn(app, plugin, "server_sources", &format!("{plugin}.{}", rec.source), "row") {
            crate::plugin_host::dormant::want_now(app, plugin);
        }
        return None;
    };
    let health = health_data(crate::servers::health::get(&opencode_kit::servers::ServerKey::new(key)).as_ref());
    let props = map([("id", Data::String(rec.id.clone())), ("key", Data::String(key.to_owned())), ("health", health)]);
    Some(render(app, p, i, &format!("server:{key}"), &f, props))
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
    let (i, f) = app.plugins.running().find_map(|(i, pl)| {
        (pl.manifest.id == plugin).then(|| pl.half.contribs.borrow().server_sources.iter().find(|c| c.spec.id == rec.source).and_then(|c| c.f("cover").cloned())).flatten().map(|f| (i, f))
    })?;
    let props = map([
        ("id", Data::String(rec.id.clone())),
        ("key", Data::String(key.to_owned())),
        ("tab", Data::String(tab.to_owned())),
        ("visit", Data::Integer(app.plugins.cover_visit.visit())),
        ("dialog", Data::Bool(crate::plugin_host::servers::dialog_shows(app))),
    ]);
    let body = render(app, p, i, &format!("cover:{key}"), &f, props);
    // Sized by the edges `view` pins it to (the main area under the titlebar), not the window's.
    Some(col().key(format!("plugin-server-cover-{key}")).fill(p.bg_base).on_press(|_: &mut App| {}).child(body))
}

// ---- Settings ----------------------------------------------------------------------------------

/// Settings › Plugins rows a plugin added (`AddSetting`), as `(key, title, description, control)`.
pub fn setting_rows(app: &App, p: &Pal, i: usize) -> Vec<(String, String, String, El)> {
    let plugin = &app.plugins.list[i];
    let rows: Vec<_> = plugin.half.contribs.borrow().settings.iter().map(|c| (c.spec.clone(), c.f("render").cloned())).collect();
    rows.into_iter()
        .map(|(spec, f)| {
            let control = f.map_or_else(el, |f| render(app, p, i, &format!("setting:{}", spec.id), &f, Data::Nil));
            (format!("plugin-{}-{}", plugin.manifest.id, spec.id), spec.title, spec.description.unwrap_or_default(), control)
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
    let f = app.plugins.list[i].half.contribs.borrow().settings_pages.iter().find(|c| c.spec.id == spec.id).and_then(|c| c.f("renderActions").cloned())?;
    Some(render(app, p, i, &format!("page-actions:{}", spec.id), &f, Data::Nil))
}

fn page_body(app: &App, p: &Pal, i: usize, spec: &opencode_plugin_spec::SettingsPageSpec, f: &JsFn) -> El {
    let target = crate::settings::search::revealed_target(app).map(str::to_owned);
    render(app, p, i, &format!("page:{}", spec.id), f, map([("target", target.map_or(Data::Nil, Data::String))]))
}

/// Whether plugin `plugin_id` is currently running and contributing a live `SettingsPage` on host
/// page `page` (such as `"updater"` on `"general"`).
pub fn has_live_settings_section(app: &App, plugin_id: &str, page: &str) -> bool {
    app.plugins.running().any(|(_, p)| {
        p.manifest.id == plugin_id
            && p.half.contribs.borrow().settings_pages.iter().any(|s| {
                s.spec.page.map(|hp| hp.as_str()) == Some(page) && s.f("render").is_some()
            })
    })
}

/// The settings pages plugins add on host page `page` (`general`, `servers`), as sections of
/// that page (`PluginSettingsSections`). A section draws its own title and list
/// (`ui.settingsList`), as Desktop's do.
pub fn settings_pages(app: &App, p: &Pal, page: &str) -> Vec<El> {
    let found = page_specs(app, Some(page));
    let indices: Vec<(usize, ())> = found.iter().map(|(i, ..)| (*i, ())).collect();
    want_asleep(app, &indices, true);
    found
        .into_iter()
        .filter_map(|(i, key, spec, f)| Some(col().key(format!("plugin-page-{key}")).w_full().child(page_body(app, p, i, &spec, f.as_ref()?))))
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
    own_page(app, key).and_then(|(i, _, spec, _)| Some(icons::resolve(&app.plugins.list[i].manifest.id, &spec.icon?)))
}

/// Error card with Reload shown when a plugin Settings page fails to render or its plugin errored.
fn page_error_card(p: &Pal, id: &str, name: &str, why: Option<&str>) -> El {
    let plugin_id = id.to_owned();
    let title = format!("{name} settings failed to render");
    let desc = why
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "This settings page stopped after a script error. Reload the plugin to try again.".to_owned());
    let btn = row()
        .key(format!("plugin-page-reload-{id}"))
        .role("button")
        .label("Reload")
        .h(28.0)
        .px(10.0)
        .center()
        .radius(6.0)
        .border(0.5, p.border)
        .hover(p.hover)
        .press(p.pressed)
        .on_press_tx(move |app: &mut App, tx: &mut Tx| {
            tx.instant();
            if dormant::wake(app, &plugin_id, dormant::Why::Use) {
                return;
            }
            if let Some(idx) = app.plugins.find(&plugin_id) {
                app.plugins.list[idx].half.failed.borrow_mut().clear();
                reload(app, idx, None);
            }
        })
        .child(text("Reload").font(UI_MED).color(p.text));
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
            let plugin = &app.plugins.list[i];
            if matches!(plugin.life, Life::Errored { .. }) {
                page_error_card(p, &plugin.manifest.id, &plugin.manifest.name, plugin.life.why())
            } else {
                want_asleep(app, &[(i, ())], true);
                return None;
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
    impl Drop for RestoreNative {
        fn drop(&mut self) {
            NATIVE.set(self.0.take());
        }
    }
    let _restore_native = RestoreNative(NATIVE.replace(Some(native)));
    let built = render_lazy(app, p, i, &format!("code:{}:{}:{key}", spec.id, sid.unwrap_or_default()), &f, ph.finish(), || {
        map([
            ("code", Data::String(code.to_owned())),
            ("language", Data::String(language.to_ascii_lowercase())),
            ("sessionId", sid.map_or(Data::Nil, |s| Data::String(s.to_owned()))),
            ("streaming", Data::Bool(streaming)),
            ("revision", Data::Integer(version as i64)),
        ])
    });
    Some(built)
}

/// A plugin's view of file `path`, when a file viewer takes its extension.
pub fn file_viewer(app: &App, p: &Pal, session: &str, directory: &str, path: &str) -> Option<El> {
    let ext = std::path::Path::new(path).extension()?.to_string_lossy().to_ascii_lowercase();
    let found: Vec<_> = each::<(), _>(app, |c| take(&c.file_viewers, "render")).into_iter().filter(|(_, (_, s, _))| s.extensions.iter().any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&ext))).collect();
    want_asleep(app, &found, true);
    let (i, (key, spec, f)) = found.into_iter().find(|(i, _)| rune::Tracked::untracked(&app.plugins).list[*i].running())?;
    let abs = if opencode_kit::path::is_absolute(path) { path.to_owned() } else { format!("{}/{path}", directory.trim_end_matches(['/', '\\'])) };
    let props = map([("path", Data::String(abs.clone())), ("sessionId", Data::String(session.to_owned())), ("directory", Data::String(directory.to_owned()))]);
    let body = render(app, p, i, &format!("file:{}:{session}:{abs}", spec.id), &f?, props);
    // `artifact-view.tsx:168`: a `flex min-h-0 flex-1 flex-col` container so the viewer owns its
    // scrollport, pinned zoom controls and centred placeholders (`office-scroll`, `office-workbook`).
    Some(col().key(format!("plugin-file-{key}")).w_full().grow(1.0).min_h(0.0).child(body))
}

// `--scene plugin-dialog`: the updater's beta notes dialog with 30 notes, as its `Dialog:Open`
// leaves it; past the normal height its content scrolls.
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("plugin-dialog", |s| {
        let note = |i: usize| serde_json::json!({ "sha": format!("{i:07}"), "type": "feat", "summary": format!("Change number {i} to the app, described in a sentence long enough to wrap") });
        let notes = serde_json::json!({ "notes": { "added": (1..=20).map(note).collect::<Vec<_>>(), "fixed": (21..=30).map(note).collect::<Vec<_>>(), "total": 30, "more": false }, "previous": "1.0.0" });
        s.plugins.dialog = Some(OpenDialog { plugin: "updater".into(), id: "beta".into(), data: services::json_to_data(&notes) });
    }),
]);
