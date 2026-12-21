//! Memoized callback evaluation, zero-clone key helpers, and split live-VM render bodies for [`super`].

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_plugin_runtime::contribs::Contrib;
use opencode_plugin_spec::{PanelSpec, PanelTab};
use opencode_ui::virtual_key::with_stack_key_parts;
use rune::{El, col};
use rune_psychoscript::{Data, JsFn};

use super::super::panel_cache::{AnswerKey, AnswerKeyRef, Listed, ListedKey, ListedKeyRef, deps_may_reenter};
use super::super::surfaces::{render_lazy, stamp_surface_deps};
use crate::App;
use crate::palette::Pal;
use crate::panels::width::quantize_bucket;
use crate::panels::{PanelTabDesc, PanelViewCtx, SessionPane};
use crate::plugin_host::services::map;
use crate::plugin_host::{Plugin, cx, epoch};

/// Borrows `c.spec.id` from `c.key` (`"<plugin>.<id>"`, already interned) without cloning when
/// it matches, falling back to an owned clone otherwise.
pub(super) fn spec_id(plugin: &str, c: &Contrib<PanelSpec>) -> Cow<'static, str> {
    match c.key.strip_prefix(plugin).and_then(|r| r.strip_prefix('.')) {
        Some(rest) if rest == c.spec.id => Cow::Borrowed(rest),
        _ => Cow::Owned(c.spec.id.clone()),
    }
}

/// True when `key` equals `"{plugin}:{id}"` without allocating.
fn is_panel_key(key: &str, plugin: &str, id: &str) -> bool {
    key.strip_prefix(plugin).and_then(|r| r.strip_prefix(':')) == Some(id)
}

/// The panel that draws tab `tab`: the panel of that id, else the instance panel.
pub(super) fn owner(all: &[Contrib<PanelSpec>], tab: &str) -> Option<usize> {
    all.iter()
        .position(|p| p.f("list").is_none() && p.spec.id == tab)
        .or_else(|| all.iter().position(|p| p.f("list").is_some()))
}

/// Narrow lookup for one owner panel's `(plugin_idx, spec_id, is_instance, fn)` without
/// cloning every `PanelSpec`, `spec.id`, or unused `JsFn` on hot memo-hit frames.
pub(super) fn find_panel_fn(app: &App, plugin: &str, tab: &str, name: &str) -> Option<(usize, Cow<'static, str>, bool, JsFn)> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let (i, p) = plugins.running().find(|(_, p)| p.manifest.id == plugin)?;
    let c = p.half.contribs.borrow();
    let q = &c.panels[owner(&c.panels, tab)?];
    Some((i, spec_id(plugin, q), q.f("list").is_some(), q.f(name)?.clone()))
}

/// `f(args)` of plugin `i`, the last answer while nothing it read changed, invoking `build_args`
/// only on a memo miss.
#[inline]
fn answer_with<A: AsRef<[Data]>>(
    app: &App,
    i: usize,
    key: &str,
    f: &JsFn,
    build_args: impl FnOnce() -> A,
) -> Option<Data> {
    match lookup_answer(app, i, key) {
        AnswerLookup::Hit(out) => out,
        AnswerLookup::Miss(t0) => {
            let args = build_args();
            eval_and_store_answer(app, i, key, f, args.as_ref(), t0)
        }
    }
}

enum AnswerLookup {
    Hit(Option<Data>),
    Miss(Option<rune::time::Instant>),
}

/// Deterministic 64-bit change-detection stamp over strictly internal numeric versions across all
/// targets (including `wasm32`, avoiding `usize`-width 32-bit truncation).
fn answer_stamp(
    app: &App,
    plugins: &crate::plugin_host::PluginHost,
    surface: (Option<u64>, u64, u64),
    deps: &[cx::Dep],
) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    (surface, epoch(), stamp_surface_deps(app, plugins, deps)).hash(&mut h);
    h.finish()
}

#[inline(never)]
fn lookup_answer(app: &App, i: usize, key: &str) -> AnswerLookup {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let p = &plugins.list[i];
    let Some(script) = p.adopted_script() else {
        return AnswerLookup::Hit(None);
    };
    let base = |deps: &[cx::Dep]| answer_stamp(app, plugins, p.half.surface_version(Some(script)), deps);
    let lookup: &(dyn AnswerKeyRef + '_) = &(&*p.half.id, key);
    let deferred = {
        let answers = plugins.panel_answers.borrow();
        match answers.get(lookup) {
            Some((v, d, deps)) if deps_may_reenter(deps) => Some((*v, d.clone(), deps.clone())),
            Some((v, d, deps)) if *v == base(deps) => return AnswerLookup::Hit(d.clone()),
            _ => None,
        }
    };
    if let Some((v, d, deps)) = deferred
        && v == base(&deps)
    {
        return AnswerLookup::Hit(d);
    }
    AnswerLookup::Miss(crate::files::trace::on().then(rune::time::Instant::now))
}

#[inline(never)]
fn eval_and_store_answer(
    app: &App,
    i: usize,
    key: &str,
    f: &JsFn,
    args: &[Data],
    t0: Option<rune::time::Instant>,
) -> Option<Data> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let p = &plugins.list[i];
    let script = p.adopted_script()?;
    let (out, deps) = cx::recording(|| {
        cx::enter(app, || {
            crate::plugin_host::runtime::engine::ready(app)
                .and_then(|e| (e.eval_fn)(script, f, args))
        })
    });
    if let Some(t0) = t0 {
        crate::files::trace::plugin(&p.half.id, "answer", &format!("{}:{key}", p.half.id), "", t0.elapsed().as_micros() as u64);
    }
    let v = answer_stamp(app, plugins, p.half.surface_version(Some(script)), &deps);
    let lookup: &(dyn AnswerKeyRef + '_) = &(&*p.half.id, key);
    let mut answers = plugins.panel_answers.borrow_mut();
    if let Some(slot) = answers.get_mut(lookup) {
        *slot = (v, out.clone(), deps);
    } else {
        answers.insert(AnswerKey { plugin: Rc::clone(&p.half.id), key: key.to_owned() }, (v, out.clone(), deps));
    }
    drop(answers);
    crate::plugin_host::services::composer_state::refresh_composer_text_observers(app);
    out
}

/// Evaluates a session-scoped `"{kind}:{id}:{session}"` callback without heap-allocating the
/// lookup key or `Data::String(session)` argument on a memo hit (for keys up to 256 bytes).
pub(super) fn answer_session(
    app: &App,
    i: usize,
    kind: &str,
    id: &str,
    session: &str,
    f: &JsFn,
) -> Option<Data> {
    with_stack_key_parts(&[kind, ":", id, ":", session], |key| {
        answer_with(app, i, key, f, || [Data::String(session.to_owned())])
    })
}

/// `list(session, open)` of an instance panel, asked again only when the script ran, the open
/// tabs changed, or something the last call read did: the strip is built every frame, and an
/// unchanged frame enters no VM.
pub(super) fn listed(
    app: &App,
    owner: &Plugin,
    list: &JsFn,
    plugin: &str,
    panel: &str,
    session: &str,
    open: &[&str],
) -> Option<Rc<[PanelTab]>> {
    let script = owner.adopted_script()?;
    // Keep `DefaultHasher`: external fast-path readers compare against `entry.asked` using it.
    let mut h = std::hash::DefaultHasher::new();
    (owner.half.surface_version(Some(script)), open).hash(&mut h);
    let asked = h.finish();
    let plugins = rune::Tracked::untracked(&app.plugins);
    let lookup: &(dyn ListedKeyRef + '_) = &(plugin, panel, session);
    let deferred = {
        let map = plugins.panel_listed.borrow();
        match map.get(lookup) {
            Some(l) if l.asked != asked => None,
            Some(l) if deps_may_reenter(&l.reads) => Some((l.read, l.reads.clone(), Rc::clone(&l.tabs))),
            Some(l) if stamp_surface_deps(app, plugins, &l.reads) == l.read => return Some(Rc::clone(&l.tabs)),
            _ => None,
        }
    };
    if let Some((read, reads, tabs)) = deferred
        && stamp_surface_deps(app, plugins, &reads) == read
    {
        return Some(tabs);
    }
    let t0 = crate::files::trace::on().then(rune::time::Instant::now);
    let open_data = Data::List(open.iter().map(|&s| Data::String(s.to_owned())).collect());
    let (answer, reads) = cx::recording(|| {
        cx::enter(app, || {
            crate::plugin_host::runtime::engine::ready(app)
                .and_then(|e| (e.eval_fn)(script, list, &[Data::String(session.to_owned()), open_data]))
        })
    });
    if let Some(t0) = t0 {
        crate::files::trace::plugin(plugin, "list", &format!("{panel}:{session}"), &format!("{open:?}"), t0.elapsed().as_micros() as u64);
    }
    let tabs: Rc<[PanelTab]> = answer
        .and_then(|d| opencode_plugin_runtime::js::decode_data::<Vec<PanelTab>>(&d).ok())
        .unwrap_or_default()
        .into();
    let read = stamp_surface_deps(app, plugins, &reads);
    let mut map = plugins.panel_listed.borrow_mut();
    let entry = Listed { asked, reads, read, tabs: Rc::clone(&tabs) };
    if let Some(slot) = map.get_mut(lookup) {
        *slot = entry;
    } else {
        map.insert(ListedKey { plugin: plugin.to_owned(), panel: panel.to_owned(), session: session.to_owned() }, entry);
    }
    drop(map);
    crate::plugin_host::services::composer_state::refresh_composer_text_observers(app);
    Some(tabs)
}

pub(super) fn answer_impl(app: &App, i: usize, key: &str, f: &JsFn, args: &[Data]) -> Option<Data> {
    answer_with(app, i, key, f, || args)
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

const MAX_DRAG_SIZES: usize = 128;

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

/// Keep the release subscription only while resizing.
fn active_resize_axes(app: &App, pane: SessionPane, mobile: bool) -> (bool, bool) {
    if mobile {
        return (false, false);
    }
    let side = app.kernel.slots.untracked(&crate::panels::SIDE);
    let sidebar_dragging = super::is_sidebar_dragging(app);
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
    let _layout = opencode_ui::virtual_key::with_prefixed_key("pane-", ctx.pane.name(), move |k| rune::memo::layout_with(k, move |r| mode(r[2])));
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
pub(super) fn render_impl(app: &App, p: &Pal, ctx: &PanelViewCtx<'_>) -> El {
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
    let hold_drag = !compact && (resize_w || resize_h) && (super::browser_drag_exempt(app, ctx.plugin, &ctx.tab.id) || super::terminal_drag_exempt(app, ctx.plugin) || super::context_drag_exempt(app, ctx.plugin));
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
        with_stack_key_parts(&key_parts, |k| col().key(k))
            .w_full()
            .h_full()
            .children(review_bar)
            .child(col().key("panel-body").w_full().grow(1.0).min_h(0.0).clip_soft(0.0).child(body))
    })
}

/// A tab's own label in the strip (`PanelSpec.label`).
pub(super) fn tab_lead_impl(app: &App, p: &Pal, plugin: &str, tab: &PanelTabDesc, selected: bool) -> Option<El> {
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
pub(super) fn tab_lead_stamp_impl(app: &App, p: &Pal, plugin: &str, tab: &PanelTabDesc, selected: bool) -> Option<u64> {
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
